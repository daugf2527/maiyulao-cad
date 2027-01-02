#![cfg(feature = "cli")]

use acadrust::{
    entities::{Solid, Wipeout},
    CadDocument, DxfWriter, EntityType, Vector2, Vector3,
};

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::path_str;

fn render(masks: &[&[(f64, f64)]], draw_last: bool) -> image::RgbImage {
    let dir = bounded_cli::hermetic_tempdir();
    let root = dir.path();
    let mut doc = CadDocument::new();
    let point = |x, y| Vector3::new(x, y, 0.);
    let solid = || {
        EntityType::Solid(Box::new(Solid::new(
            point(20., 20.),
            point(80., 20.),
            point(20., 80.),
            point(80., 80.),
        )))
    };
    if !draw_last {
        doc.add_entity(solid()).unwrap();
    }
    for mask in masks {
        let points: Vec<_> = mask.iter().map(|&(x, y)| Vector2::new(x, y)).collect();
        doc.add_entity(EntityType::Wipeout(Box::new(Wipeout::polygonal(&points, 0.))))
            .unwrap();
    }
    if draw_last {
        doc.add_entity(solid()).unwrap();
    }
    let source = root.join("sheet.dxf");
    let png = root.join("out.png");
    DxfWriter::new(&doc).write_to_file(&source).unwrap();
    bounded_cli::run_json(
        &[
            "render",
            path_str(&source),
            "--layout",
            "Model",
            "--no-rotate",
            "--bbox",
            "0,0,100,100",
            "--max-px",
            "1000",
            "-o",
            path_str(&png),
            "--json",
        ],
        root,
        "wipeout",
    );
    image::open(png).unwrap().to_rgb8()
}

#[test]
fn adjoining_wipeouts_cover_the_same_pixels_as_a_single_mask() {
    let rect = |a, b| [(a, 10.), (b, 10.), (b, 90.), (a, 90.)];
    let whole = render(&[&rect(10., 90.)], false);
    let bg = whole[(0, 0)];
    assert_eq!(whole[(500, 500)], bg);
    // The shared edge crosses pixel interiors at this scale.
    let left = rect(10., 50.05);
    let right = rect(50.05, 90.);
    let tiles: &[&[(f64, f64)]] = &[&left, &right];
    assert_ne!(render(tiles, true)[(500, 500)], bg);
    assert_ne!(
        render(&[&rect(10., 48.), &rect(52., 90.)], false)[(500, 500)],
        bg
    );
    let same_as_whole = |masks: &[&[(f64, f64)]], case: &str| {
        let actual = render(masks, false);
        assert_eq!(actual.dimensions(), whole.dimensions());
        let changed = actual
            .pixels()
            .zip(whole.pixels())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(changed, 0, "{case}: pixels differing from a single mask");
    };
    same_as_whole(tiles, "vertical seam");
    same_as_whole(&[&left, &rect(90., 50.05)], "opposite winding");
    same_as_whole(&[&left, &rect(48., 90.)], "overlap");
    let lower = [(10., 10.), (90., 10.), (10., 90.)];
    let upper = [(90., 10.), (90., 90.), (10., 90.)];
    same_as_whole(&[&lower, &upper], "diagonal seam");
}
