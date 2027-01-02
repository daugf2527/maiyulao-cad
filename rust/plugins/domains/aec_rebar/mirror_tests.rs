//! A stack follows the local line direction even when its projected baseline is reflected.
use super::report_from_entities;
use crate::scene_ir::spatial::Representation;
use acadrust::entities::{
    EntityType, Insert, LeaderContentType, LeaderLine, LeaderRoot, MText, MultiLeader, Table,
    Text, Tolerance,
};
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

/// Table cells and tolerance frames have no extrusion of their own, so only the placement can
/// reflect them. A TOLERANCE reports its projected baseline and mirrors like TEXT; a cell
/// reports a fixed 0 degree baseline and is judged against it, so it mirrors at sy=-1 (where it
/// must agree with an unrotated TEXT in the same block, or a header TEXT over a cell stops
/// pairing) and stays unmirrored at sx=-1, where local +Y still points up.
#[test]
fn table_cells_and_tolerances_share_the_insert_frame_with_text() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("SCHED");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut header = Text::with_value("KL4(3) 250×400".to_owned(), Vector3::new(0., 30., 0.))
        .with_height(10.);
    header.common.owner_handle = owner;
    doc.add_entity(EntityType::Text(Box::new(header))).unwrap();
    // One cell centred at local (8, 15): one line below the header and within one height of
    // its start along the baseline.
    let mut table = Table::new(Vector3::new(0., 20., 0.), 1, 1);
    table.columns[0].width = 16.;
    table.rows[0].height = 10.;
    table.set_cell_text(0, 0, "4Φ22");
    table.common.owner_handle = owner;
    doc.add_entity(EntityType::Table(Box::new(table))).unwrap();
    let mut tol = Tolerance::default();
    tol.text = "%%v0.05%%vA".to_owned();
    tol.insertion_point = Vector3::new(40., 0., 0.);
    tol.common.owner_handle = owner;
    doc.add_entity(EntityType::Tolerance(Box::new(tol))).unwrap();
    let scalings = [(1., 1.), (-1., 1.), (1., -1.), (-1., -1.)];
    for (i, (sx, sy)) in scalings.into_iter().enumerate() {
        let mut insert = Insert::new("SCHED", Vector3::new(i as f64 * 300., 100., 0.));
        insert.set_x_scale(sx);
        insert.set_y_scale(sy);
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    }
    let scene =
        crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let rows: Vec<_> = scene.entities.iter().collect();
    let placement = |e: &super::SceneEntity| {
        let x = e.points.first()?[0];
        (0..scalings.len()).find(|&i| (x - i as f64 * 300.).abs() <= 100.)
    };
    let mut seen = [0usize; 4];
    for row in rows
        .iter()
        .filter(|e| {
            matches!(
                e.representation,
                Representation::TextAnchor | Representation::TableCell | Representation::Tolerance
            )
        })
    {
        let i = placement(row).expect("row inside a placement");
        let (sx, sy) = scalings[i];
        let kind = row.representation;
        let expected = match kind {
            Representation::TableCell => sy < 0.,
            _ => sx * sy < 0.,
        };
        assert_eq!(row.text_frame_mirrored, expected, "{kind:?} at sx={sx} sy={sy}");
        seen[i] += 1;
    }
    assert_eq!(seen, [3; 4], "TEXT, one cell and one TOLERANCE per placement");
    // At rotation 0 the unreflected and the sy=-1 placements keep TEXT and the cell on the
    // same reported baseline, so the bar in the cell still hangs from the header.
    let marks = report_from_entities(&rows, 4, Some(0.001)).unwrap().marks;
    let mut paired = 0;
    for bar in marks.iter().filter(|m| m.raw == "4Φ22") {
        let cell = rows
            .iter()
            .find(|e| {
                e.representation == Representation::TableCell
                    && e.insert_handle_path.iter().eq(bar.insert_handle_path.iter())
            })
            .expect("cell row for the bar");
        if scalings[placement(cell).expect("cell inside a placement")].0 < 0. {
            // sx=-1 turns TEXT to 180 degrees while cells keep reporting 0: not a stack.
            continue;
        }
        let beam = marks
            .iter()
            .find(|m| m.raw.starts_with("KL4") && m.insert_handle_path == bar.insert_handle_path)
            .unwrap();
        assert_eq!(bar.member_handle.as_ref(), Some(&beam.handle), "{bar:?}");
        paired += 1;
    }
    assert_eq!(paired, 2);
}

/// A MULTILEADER row reports a fixed 0 degree baseline, so its frame flag follows local +Y
/// against that baseline, as a table cell's does. It mirrors at sy=-1, where an unrotated TEXT
/// in the same block also mirrors, instead of always reading as unmirrored; at sx=-1 local +Y
/// still points up and the row stays unmirrored.
#[test]
fn multileader_rows_record_the_frame_against_their_fixed_baseline() {
    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("CALLOUT");
    block.handle = doc.allocate_handle();
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut ml = MultiLeader::new();
    ml.content_type = LeaderContentType::MText;
    ml.context.set_text_content("KL4(3) 250×400", Vector3::new(20., 30., 0.));
    ml.context.text_height = 10.;
    let mut root = LeaderRoot::new(0);
    root.connection_point = Vector3::new(15., 30., 0.);
    root.direction = Vector3::new(1., 0., 0.);
    root.landing_distance = 5.;
    root.add_line(LeaderLine::from_points(0, vec![Vector3::new(0., 0., 0.)]));
    ml.context.leader_roots.push(root);
    ml.common.owner_handle = owner;
    doc.add_entity(EntityType::MultiLeader(Box::new(ml))).unwrap();
    let scalings = [(1., 1.), (-1., 1.), (1., -1.), (-1., -1.)];
    for (i, (sx, sy)) in scalings.into_iter().enumerate() {
        let mut insert = Insert::new("CALLOUT", Vector3::new(i as f64 * 300., 100., 0.));
        insert.set_x_scale(sx);
        insert.set_y_scale(sy);
        doc.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
    }
    let scene =
        crate::scene_ir::build_normalized_scene_with_opts(&doc, None, "Model", false, &[]).unwrap();
    let mut seen = [0usize; 4];
    for row in scene.entities.iter().filter(|e| e.representation == Representation::Leader) {
        let cx = 0.5 * (row.bbox[0] + row.bbox[2]);
        let i = (0..scalings.len())
            .find(|&i| (cx - i as f64 * 300.).abs() <= 100.)
            .expect("row inside a placement");
        let (sx, sy) = scalings[i];
        assert!(row.text.is_some(), "MULTILEADER at sx={sx} sy={sy} lost its text");
        assert_eq!(row.text_frame_mirrored, sy < 0., "MULTILEADER at sx={sx} sy={sy}");
        seen[i] += 1;
    }
    assert_eq!(seen, [1; 4], "one MULTILEADER row per placement");
}
