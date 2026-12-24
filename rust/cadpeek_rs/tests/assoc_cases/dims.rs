use super::{
    move_line, CadDocument, Dimension, DimensionOsnap, DwgReader, DwgWriter, EntityType, Handle,
    Line, Vector3,
};
use acadrust::{entities::DimensionLinear, tables::BlockRecord};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::json;
use std::fs;

#[path = "../support/mod.rs"]
mod support;

// Synthetic TTF made with FontBuilder. Two rectangular glyphs: A from
// y=0 to 750, 4 from -50 to 850. No other printable characters.
const FONT: &str = concat!(
    "AAEAAAAKAIAAAwAgT1MvMkUURJkAAAEoAAAAYGNtYXAAYQCDAAABkAAAADxnbHlmFJMG5gAAAdQAAAA0aGVhZC+w",
    "gCAAAACsAAAANmhoZWEFegHEAAAA5AAAACRobXR4AiYAZAAAAYgAAAAIbG9jYQANABoAAAHMAAAACG1heHAABQAG",
    "AAABCAAAACBuYW1lPeYdJAAAAggAAAB4cG9zdAApABcAAAKAAAAAKAABAAAAAQAABqTE518PPPUAAwPoAAAAAOdS",
    "nhAAAAAA51KeEAAy/84BwgNSAAAAAwACAAAAAAAAAAEAAAOE/5wAAAH0ADIAMgHCAAEAAAAAAAAAAAAAAAAAAAAB",
    "AAEAAAADAAQAAQAAAAAAAgAAAAAAAAAAAAAAAAAAAAAAAwH0AZAABQAEAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    "AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAPz8/PwAAADQAQQOE/5wAAAOEAGQAAAAAAAAAAAAAAAAAAAAgAAAB9AAy",
    "ADIAMgAAAAIAAAADAAAAFAADAAEAAAAUAAQAKAAAAAYABAABAAIANABB//8AAAA0AEH////O/8AAAQAAAAAAAAAA",
    "AAAADQAaAAEAMgAAAcIC7gADAAAzESERMgGQAu79EgAAAQAy/84BwgNSAAMAABcRIREyAZAyA4T8fAAAAAQANgAB",
    "AAAAAAABAA8AAAABAAAAAAACAAcADwADAAEECQABAB4AFgADAAEECQACAA4ANFRlc3QgRGltZW5zaW9uc1JlZ3Vs",
    "YXIAVABlAHMAdAAgAEQAaQBtAGUAbgBzAGkAbwBuAHMAUgBlAGcAdQBsAGEAcgACAAAAAAAAAAAAAAAAAAAAAAAA",
    "AAAAAAAAAAAAAAAAAAMAAAAkABc=",
);

fn measured_dimension() -> (CadDocument, Handle, Handle) {
    let mut doc = CadDocument::new();
    let mut arrow = BlockRecord::new("_ArchTick");
    arrow.handle = doc.allocate_handle();
    arrow.block_entity_handle = doc.allocate_handle();
    arrow.block_end_handle = doc.allocate_handle();
    let style = doc.dim_styles.get_mut("Standard").unwrap();
    style.dimblk = arrow.handle;
    style.dimblk_name = arrow.name.clone();
    style.dimtad = 1;
    style.dimscale = 1.;
    style.dimtxt = 2.5;
    style.dimgap = 0.5;
    style.dimdec = 0;
    style.dimlunit = 2;
    style.dimtxsty = "Standard".into();
    let face = doc.text_styles.get_mut("Standard").unwrap();
    face.font_file.clear();
    face.true_type_font = "Test Dimensions".into();
    doc.block_records.add(arrow).unwrap();
    let line = doc
        .add_entity(EntityType::Line(Line::from_coords(
            100., 0., 0., 100., 20., 0.,
        )))
        .unwrap();
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(100., 0., 0.));
    dim.set_offset(10.);
    dim.base.definition_point = dim.definition_point;
    dim.base.actual_measurement = 100.;
    let h = doc
        .add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
        .unwrap();
    doc.build_dimension_block(h).unwrap();
    doc.associate_dimension_point(h, 1, line, DimensionOsnap::Start)
        .unwrap();
    (doc, line, h)
}

#[test]
fn ink_requires_exact_family_and_complete_glyph_coverage() {
    let dir = support::hermetic_tempdir();
    let font = dir.path().join("fixture.ttf");
    fs::write(&font, STANDARD.decode(FONT).unwrap()).unwrap();
    let (doc, line, h) = measured_dimension();
    let src = dir.path().join("source.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let version = _rust_core::scene_ir::drawing_snapshot_version(&src).unwrap();
    let spec = dir.path().join("edit.json");
    for (n, (family, x, expected_height)) in [
        ("Test Dimensions", 44., 3.),
        ("Test Dimension", 44., 2.5),
        ("Test Dimensions", 45., 2.5),
    ]
    .into_iter()
    .enumerate()
    {
        let dst = dir.path().join(format!("out{n}.dwg"));
        let request =
            json!({"snapshot_version":version,"operations":[move_line(line,[x-100.,0.])]});
        fs::write(&spec, request.to_string()).unwrap();
        let run = support::hermetic_cmd()
            .args([
                "annotate",
                support::path_str(&src),
                "--edit",
                support::path_str(&spec),
                "-o",
                support::path_str(&dst),
                "--json",
            ])
            .env(
                "MAIYULAO_DIMENSION_FONTS",
                json!({(family):font}).to_string(),
            )
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{} {}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        let saved = DwgReader::from_file(&dst).unwrap().read().unwrap();
        let Some(EntityType::Dimension(d)) = saved.get_entity(h) else {
            panic!()
        };
        let base = d.base();
        let block = saved.block_records.get(&base.block_name).unwrap();
        let t = block
            .entity_handles
            .iter()
            .find_map(|&id| match saved.get_entity(id)? {
                EntityType::MText(t) => Some(t),
                _ => None,
            })
            .unwrap();
        assert!(t.value.ends_with(&x.to_string()));
        assert_eq!(t.extents_height, expected_height);
        assert_eq!(base.text_middle_point, t.insertion_point);
        assert_eq!(
            t.insertion_point.y,
            base.definition_point.y + 0.5 + expected_height * 0.5
        );
        if n == 0 {
            assert_eq!(t.extents_width, 3.);
        }
    }
}
