use super::*;
use crate::compiler_host::{eval_cad_script, CompilerEvalOpts};
use acadrust::{entities::AttributeDefinition, tables::BlockRecord, DwgReader, DxfReader};

fn placed(sx: f64, sy: f64, degrees: f64, mirror: bool) -> AttributeEntity {
    let mut doc = CadDocument::new();
    doc.header.mirror_text = mirror;
    let mut block = BlockRecord::new("PART");
    block.handle = doc.allocate_handle();
    let mut def = AttributeDefinition::new("ID".into(), "ID".into(), "A".into())
        .with_position(Vector3::new(2., 3., 0.))
        .with_height(2.5)
        .with_rotation_degrees(degrees);
    def.common.owner_handle = block.handle;
    def.width_factor = 0.75;
    doc.block_records.add(block).unwrap();
    doc.add_entity(EntityType::AttributeDefinition(Box::new(def)))
        .unwrap();
    let mut ins = Insert::new("PART", Vector3::new(20., 30., 0.))
        .with_scale(sx, sy, 1.)
        .with_rotation(std::f64::consts::FRAC_PI_2);
    attach(&mut doc, &mut ins, Values::new()).unwrap();
    ins.attributes.remove(0)
}

fn close(actual: f64, expected: f64) {
    assert!((actual - expected).abs() <= 1e-9, "{actual} != {expected}");
}

#[test]
fn insert_metrics_follow_the_transformed_glyph_axes() {
    let straight = placed(2., 0.5, 0., false);
    close(straight.height, 1.25);
    close(straight.width_factor, 3.);
    close(straight.insertion_point.x, 18.5);
    close(straight.insertion_point.y, 34.);
    assert_eq!(straight.alignment_point, Vector3::ZERO);

    // A vertical baseline exchanges the roles of the two scales.
    let vertical = placed(2., 0.5, 90., false);
    close(vertical.height, 5.);
    close(vertical.width_factor, 0.75 / 4.);
    close(vertical.rotation, std::f64::consts::PI);
    let uniform = placed(3., 3., 30., false);
    close(uniform.height, 7.5);
    close(uniform.width_factor, 0.75);
    close(uniform.rotation, 120_f64.to_radians());
    close(uniform.oblique_angle, 0.);
}

#[test]
fn insert_metrics_preserve_tilt_and_mirror_policy() {
    let tilted = placed(2., 1., 45., false);
    close(
        tilted.rotation,
        std::f64::consts::FRAC_PI_2 + 0.5_f64.atan(),
    );
    close(tilted.height, 2.5 * 2. / 2.5_f64.sqrt());
    close(tilted.width_factor, 0.75 * 2.5 / 2.);
    close(tilted.oblique_angle.tan(), -0.75);
    let mirrored = placed(-2., 0.5, 0., true);
    close(mirrored.height, 1.25);
    close(mirrored.width_factor, 3.);
    close(mirrored.insertion_point.x, 18.5);
    close(mirrored.insertion_point.y, 26.);
    assert_eq!(mirrored.text_generation_flags & 2, 2);
    let readable = placed(-2., 0.5, 0., false);
    assert_eq!(readable.text_generation_flags & 6, 0);
    close(readable.rotation, std::f64::consts::FRAC_PI_2);
    assert!(readable.insertion_point.y < mirrored.insertion_point.y);
    let upside_down = placed(2., -0.5, 0., true);
    close(upside_down.insertion_point.x, 21.5);
    close(upside_down.insertion_point.y, 34.);
    close(upside_down.rotation, 270_f64.to_radians());
    let half_turn = placed(-2., -0.5, 0., false);
    close(half_turn.rotation, 270_f64.to_radians());
    close(half_turn.insertion_point.x, 21.5);
    close(half_turn.insertion_point.y, 26.);
    assert_eq!(half_turn.text_generation_flags & 6, 0);
}

#[test]
fn insert_metrics_reject_overflow_before_creating_a_child() {
    let mut attr = AttributeEntity::simple("ID", "A");
    let ins = Insert::new("PART", Vector3::ZERO).with_scale(1., f64::MAX, 1.);
    assert!(place_attribute(&mut attr, &ins, false).is_err());
}

#[test]
fn insert_metrics_survive_cad_readback_and_decompile_replay() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CompilerEvalOpts {
        workspace: Some(dir.path().to_owned()),
        ..Default::default()
    };
    let dec = eval_cad_script(
        r#"
const d = new cad.Drawing({ units: "mm" });
d.block("PART", b => {
  b.line(0, 0, 30, 0);
  b.attdef("ID", 2, 3, { height: 2.5 });
});
d.insert("PART", 0, 0, { scale_x: 2, scale_y: 0.5, attrs: { ID: "A" } });
d.insert("PART", 70, 0, { scale_x: 1, scale_y: 3, attrs: { ID: "B" } });
d.save("original.dxf");
const doc = cad.open("original.dxf", { layout: "Model", auto_rotate: false });
const dec = doc.decompile();
doc.close();
return dec;
"#,
        &opts,
    )
    .unwrap();
    let code = dec["result"]["code"].as_str().unwrap();
    eval_cad_script(&format!("{code}\nd.save(\"replay.dwg\");"), &opts).unwrap();
    for doc in [
        DxfReader::from_file(dir.path().join("original.dxf"))
            .unwrap()
            .read()
            .unwrap(),
        DwgReader::from_file(dir.path().join("replay.dwg"))
            .unwrap()
            .read()
            .unwrap(),
    ] {
        let mut seen = Vec::new();
        for &handle in &doc
            .block_records
            .get("*Model_Space")
            .unwrap()
            .entity_handles
        {
            let Some(ins) = doc.get_entity(handle).and_then(cad_kernel::as_insert) else {
                continue;
            };
            let a = &ins.attributes[0];
            let (height, width) = match a.value.as_str() {
                "A" => (1.25, 4.),
                "B" => (7.5, 1. / 3.),
                _ => panic!("unexpected attribute"),
            };
            close(a.height, height);
            close(a.width_factor, width);
            seen.push(a.value.as_str());
        }
        seen.sort_unstable();
        assert_eq!(seen, ["A", "B"]);
    }
}
