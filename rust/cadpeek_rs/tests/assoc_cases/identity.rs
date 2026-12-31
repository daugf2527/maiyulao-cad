use super::*;

#[test]
fn repeated_support_or_seed_on_changed_edge_cannot_be_published() {
    let dir = tempfile::tempdir().unwrap();
    for duplicate in [true, false] {
        let (mut d, a, id) = super::relink::rectangle();
        let Some(EntityType::Hatch(fill)) = d.get_entity_mut(id) else {
            panic!()
        };
        if duplicate {
            fill.paths[0].boundary_handles.push(a);
        } else {
            fill.seed_points[0].y = 2.;
        }
        let src = dir.path().join(format!("{duplicate}.dwg"));
        let dst = dir.path().join("rejected.dwg");
        DwgWriter::write_to_file(&src, &d).unwrap();
        let before = std::fs::read(&src).unwrap();
        let mut op = move_line(a, [0., 2.]);
        op["on_association"] = json!("reconnect");
        let err = edit(&src, &dst, json!([op])).unwrap_err();
        assert!(
            err.contains(if duplicate {
                "repeated or null HATCH support"
            } else {
                "seed crossed HATCH boundary"
            }),
            "{err}"
        );
        assert!(!dst.exists());
        assert_eq!(before, std::fs::read(&src).unwrap());
    }
}
