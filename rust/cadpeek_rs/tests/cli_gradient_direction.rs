#![cfg(feature = "cli")]
//! Which of its two colors a gradient HATCH has in the middle.
use std::path::Path;

#[path = "support/bounded_cli.rs"]
mod bounded_cli;
use bounded_cli::{hermetic_tempdir, path_str, run_json};

fn eval(dir: &Path, code: &str, tag: &str) {
    let result = run_json(&["eval", "--workspace", path_str(dir), "--code", code, "--json"], dir, tag);
    assert_eq!(result["ok"], true, "{result}");
}

/// Saves `<name>.dxf`: a square filled with a gradient from red to blue.
fn draw(dir: &Path, name: &str) {
    let code = format!(
        r#"const d = new cad.Drawing({{ units: "mm" }});
        d.hatch([[0, 0], [100, 0], [100, 100], [0, 100]], {{ gradient: {{ name: "{name}", angle_deg: 0,
            colors: [{{ pos: 0, rgb: [255, 0, 0] }}, {{ pos: 1, rgb: [0, 0, 255] }}] }} }});
        return d.save("{name}.dxf");"#
    );
    eval(dir, &code, name);
}

/// Whether the filled square is more red than blue in its middle and at the middle of its left side.
fn is_red(dir: &Path, drawing: &str) -> (bool, bool) {
    let out = dir.join(format!("{drawing}.png"));
    let source = dir.join(drawing);
    run_json(&["render", path_str(&source), "-o", path_str(&out), "--json"], dir, drawing);
    let picture = image::open(&out).expect("open picture").to_rgb8();
    let filled = || picture.enumerate_pixels().filter(|p| p.2 .0 != [255; 3]);
    let (left, right) = (filled().map(|p| p.0).min().unwrap(), filled().map(|p| p.0).max().unwrap());
    let (top, bottom) = (filled().map(|p| p.1).min().unwrap(), filled().map(|p| p.1).max().unwrap());
    let red_at = |x: u32| {
        let [r, _, b] = picture.get_pixel(x, (top + bottom) / 2).0;
        r > b
    };
    (red_at((left + right) / 2), red_at(left + (right - left) / 50))
}

#[test]
fn an_inverted_gradient_swaps_its_colors() {
    let dir = hermetic_tempdir();
    for name in ["CYLINDER", "CURVED", "SPHERICAL", "HEMISPHERICAL"] {
        let inverted = format!("INV{name}");
        draw(dir.path(), name);
        draw(dir.path(), &inverted);
        assert_eq!(is_red(dir.path(), &format!("{name}.dxf")), (false, true), "{name}");
        assert_eq!(is_red(dir.path(), &format!("{inverted}.dxf")), (true, false), "{inverted}");
    }
}

#[test]
fn a_radial_gradient_keeps_its_middle_through_pdf() {
    let dir = hermetic_tempdir();
    for name in ["SPHERICAL", "INVSPHERICAL"] {
        draw(dir.path(), name);
        let code = format!(
            r#"cad.render("{name}.dxf", "{name}.pdf"); return cad.importPdf("{name}.pdf", "{name}_back.dxf");"#
        );
        eval(dir.path(), &code, "import");
        assert_eq!(
            is_red(dir.path(), &format!("{name}_back.dxf")),
            is_red(dir.path(), &format!("{name}.dxf")),
            "{name}"
        );
    }
}
