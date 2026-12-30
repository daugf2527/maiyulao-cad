#![cfg(feature = "cli")]
//! A TEXT baseline follows its object coordinate system in both query and PNG (#1084).
use acadrust::{
    entities::{Text, TextHorizontalAlignment as Align},
    types::Vector3,
    CadDocument, DxfWriter, EntityType,
};

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

#[test]
fn text_bounds_and_ink_follow_the_baseline_from_the_world_anchor() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    check_anchor(dir, 0., 0., "--bbox=-100,-50,100,50");
    check_anchor(dir, 100., 40., "--bbox=0,0,200,100");
}

fn check_anchor(dir: &std::path::Path, x: f64, y: f64, window: &str) {
    for z in [1., -1.] {
        for (align, offset) in [(Align::Left, 0.), (Align::Center, 20.), (Align::Right, 40.)] {
            let name = format!("{align:?}_{z}_{x}");
            let dxf = dir.join(format!("{name}.dxf"));
            let png = dxf.with_extension("png");
            // Group 11 at the origin is still an explicit anchor.
            let anchor = Vector3::new(z * x, y, 0.);
            let insertion = Vector3::new(anchor.x - offset, anchor.y, 0.);
            let mut text = Text::with_value("HHHHHH", insertion).with_height(10.);
            text.normal = Vector3::new(0., 0., z);
            text.horizontal_alignment = align;
            text.alignment_point = (align != Align::Left).then_some(anchor);
            let mut doc = CadDocument::new();
            doc.add_entity(EntityType::Text(Box::new(text))).unwrap();
            DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

            let file = path_str(&dxf);
            let query = run_json(&["query", file, "--include-points", "--json"], dir, "query");
            let row = &query["entities"][0];
            let angle = row["rotation_deg"].as_f64().unwrap().abs();
            assert_eq!(angle, if z > 0. { 0. } else { 180. }, "{name}: {row}");
            assert_eq!(row["points"][0][0].as_f64(), Some(x), "{name}: {row}");
            let [x0, y0, x1, y1]: [f64; 4] =
                std::array::from_fn(|i| row["bbox"][i].as_f64().unwrap());
            assert!(x0 < x1 && y0 == y && y1 == y + 10., "{name}: {row}");
            let side = match align {
                Align::Left => z,
                Align::Right => -z,
                _ => 0.,
            };
            let x_anchor = if side > 0. {
                x0
            } else if side < 0. {
                x1
            } else {
                (x0 + x1) / 2.
            };
            assert_eq!(x_anchor, x, "{name}: {row}");

            let inspect = run_json(&["inspect", file, "--json"], dir, "inspect");
            let label = &inspect["inspect"]["texts"][0];
            assert_eq!(label["x"].as_f64(), Some(x), "{name}: {label}");
            assert_eq!(label["y"].as_f64(), Some(y), "{name}: {label}");

            // A fixed window keeps the anchor on the centre column even if the bbox is wrong.
            let args = [
                "render",
                file,
                window,
                "--theme",
                "bw",
                "--max-px",
                "480",
                "-o",
                path_str(&png),
                "--json",
            ];
            run_json(&args, dir, "render");
            let image = image::open(&png).unwrap().to_luma8();
            let mut ink = [0, 0];
            for (x, _, pixel) in image.enumerate_pixels() {
                if pixel.0[0] < 128 {
                    ink[usize::from(x >= image.width() / 2)] += 1;
                }
            }
            let [left, right] = ink;
            let correct = if side > 0. {
                right > 4 * left
            } else if side < 0. {
                left > 4 * right
            } else {
                left < 2 * right && right < 2 * left
            };
            assert!(correct, "{name}: left/right ink {ink:?}");
        }
    }
}
