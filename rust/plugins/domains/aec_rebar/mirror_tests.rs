//! A stack follows the local line direction even when its projected baseline is reflected.
use super::report_from_entities;
use acadrust::entities::{EntityType, Insert, MText, Text};
use acadrust::tables::BlockRecord;
use acadrust::{CadDocument, Vector3};

// The parent module is already test-gated, but `scripts/ci/verify_architecture_gates.py`
// classifies each item by its own `#[cfg(test)]`/`#[test]` attribute. Without it these
// helpers count as production code (raw `CadDocument`, `EntityType::Insert(`, `.unwrap()`).
#[cfg(test)]
fn stack(mtext: bool, normal_z: f64) -> CadDocument {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("MARKS");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    for (y, value) in [(30., "KL4(3) 250×400"), (15., "4Φ22"), (0., "KZ1 600×500")] {
        let at = Vector3::new(0., y, 0.);
        let row = if mtext {
            let mut note = MText::with_value(value.to_owned(), at)
                .with_height(10.)
                .with_width(0.);
            note.common.owner_handle = owner;
            EntityType::MText(Box::new(note))
        } else {
            let mut text = Text::with_value(value.to_owned(), at).with_height(10.);
            text.normal = Vector3::new(0., 0., normal_z);
            text.common.owner_handle = owner;
            EntityType::Text(Box::new(text))
        };
        doc.add_entity(row).unwrap();
    }
    doc
}

#[cfg(test)]
fn check_insertions(mut doc: CadDocument) {
    // All placements use the same definition. A reversed stack would select the column.
    for (i, (sx, sy)) in [(1., 1.), (-1., 1.), (1., -1.), (-1., -1.)]
        .into_iter()
        .enumerate()
    {
        let mut insert = Insert::new("MARKS", Vector3::new(i as f64 * 300., 100., 0.));
        insert.set_x_scale(sx);
        insert.set_y_scale(sy);
        insert.rotation = 0.6;
        doc.add_entity(EntityType::Insert(Box::new(insert)))
            .unwrap();
    }
    let scene =
        crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let rows: Vec<_> = scene.entities.iter().collect();
    let marks = report_from_entities(&rows, 4, Some(0.001)).unwrap().marks;
    let bars: Vec<_> = marks.iter().filter(|m| m.raw == "4Φ22").collect();
    assert_eq!(bars.len(), 4);
    for bar in bars {
        let header = marks
            .iter()
            .find(|m| m.raw.starts_with("KL4") && m.insert_handle_path == bar.insert_handle_path)
            .unwrap();
        assert_eq!(bar.member_handle.as_ref(), Some(&header.handle), "{bar:?}");
        assert_eq!(
            bar.member_handle_path.as_ref(),
            Some(&header.insert_handle_path)
        );
        assert_eq!(bar.longitudinal[0].position, Some("top"));
        assert!(!bar.degraded);
    }
}

#[test]
fn text_stack_follows_the_insert_frame() {
    check_insertions(stack(false, 1.));
}

#[test]
fn mtext_stack_follows_the_insert_frame() {
    check_insertions(stack(true, 1.));
}

#[test]
fn negative_z_text_and_insert_reflections_compose() {
    check_insertions(stack(false, -1.));
}

#[test]
fn a_nearer_header_with_the_opposite_up_direction_cannot_claim_the_row() {
    for sign in [1., -1.] {
        let mut doc = CadDocument::new();
        // All baselines point right. The column faces the other way across the bar.
        for (value, y, z) in [
            ("KL4(3) 250×400", 30., sign),
            ("4Φ22", 15., sign),
            ("KZ1 600×500", 1., -sign),
        ] {
            let at = Vector3::new(0., y * sign, 0.);
            let mut text = Text::with_value(value.to_owned(), at).with_height(10.);
            text.normal = Vector3::new(0., 0., z);
            if z < 0. {
                text.rotation = std::f64::consts::PI;
            }
            doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
        }
        let scene =
            crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[])
                .unwrap();
        let rows: Vec<_> = scene.entities.iter().collect();
        let marks = report_from_entities(&rows, 4, Some(0.001)).unwrap().marks;
        let beam = marks.iter().find(|m| m.raw.starts_with("KL4")).unwrap();
        let bar = marks.iter().find(|m| m.raw == "4Φ22").unwrap();
        assert_eq!(bar.member_handle.as_ref(), Some(&beam.handle));
        assert_eq!(bar.longitudinal[0].position, Some("top"));
    }
}
