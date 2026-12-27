#![cfg(feature = "cli")]

use _rust_core::{
    render::render_file_with_options,
    svg_labels::{export_svg, SvgExportOpts},
};
use acadrust::{
    entities::hatch::{BoundaryEdge, BoundaryPath, BoundaryPathFlags, Hatch, HatchGradientPattern, PolylineEdge},
    types::Transparency,
    CadDocument, Color, DxfWriter, EntityType, Vector3,
};

fn square_gradient_hatch(x0: f64, y0: f64, size: f64, grad: HatchGradientPattern, tr: Transparency) -> EntityType {
    let mut h = Hatch::solid();
    let mut flags = BoundaryPathFlags::POLYLINE;
    flags.set_external(true);
    let mut bp = BoundaryPath::with_flags(flags);
    bp.add_edge(BoundaryEdge::Polyline(PolylineEdge {
        vertices: vec![
            Vector3::new(x0, y0, 0.0),
            Vector3::new(x0 + size, y0, 0.0),
            Vector3::new(x0 + size, y0 + size, 0.0),
            Vector3::new(x0, y0 + size, 0.0),
        ],
        is_closed: true,
    }));
    h.add_path(bp);
    h.gradient_color = grad;
    h.common.transparency = tr;
    EntityType::Hatch(Box::new(h))
}

#[test]
fn svg_and_png_render_radial_and_multistop_gradients_with_transparency() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let dxf_path = dir.path().join("grads.dxf");
    let svg_path = dir.path().join("grads.svg");
    let png_path = dir.path().join("grads.png");

    let mut doc = CadDocument::new();

    // 1. Legacy 3-stop LINEAR gradient (e.g. Ultraman-style DWG preview compatibility)
    let mut g_lin = HatchGradientPattern::new();
    g_lin.enabled = true;
    g_lin.name = "LINEAR".to_owned();
    g_lin.angle = 0.0;
    g_lin.add_color(0.0, Color::from_rgb(255, 0, 0));
    g_lin.add_color(0.5, Color::from_rgb(0, 255, 0));
    g_lin.add_color(1.0, Color::from_rgb(0, 0, 255));
    doc.add_entity(square_gradient_hatch(0.0, 0.0, 100.0, g_lin, Transparency::OPAQUE))
        .expect("add linear hatch");

    // 2. SPHERICAL radial gradient with 50% transparency
    let mut g_rad = HatchGradientPattern::new();
    g_rad.enabled = true;
    g_rad.name = "SPHERICAL".to_owned();
    g_rad.add_color(0.0, Color::from_rgb(255, 255, 0));
    g_rad.add_color(1.0, Color::from_rgb(20, 40, 180));
    doc.add_entity(square_gradient_hatch(150.0, 0.0, 100.0, g_rad, Transparency::from_percent_points(50.0)))
        .expect("add radial hatch");

    DxfWriter::new(&doc)
        .write_to_file(&dxf_path)
        .expect("write grads.dxf");

    let svg_out = export_svg(&SvgExportOpts {
        path: dxf_path.to_str().unwrap(),
        out_svg_path: svg_path.to_str().unwrap(),
        layout: "Model",
        auto_rotate: false,
        theme: "light",
        bbox_override: None,
        max_px: 800,
        ctb_path: None,
        layers: None,
        font_path: None,
        shx_dir: None,
    })
    .expect("export svg");
    assert!(svg_out.ok);
    let svg = std::fs::read_to_string(&svg_path).expect("read svg");
    assert!(svg.contains("<linearGradient"), "expected linearGradient in svg:\n{svg}");
    assert!(svg.contains("<radialGradient"), "expected radialGradient in svg:\n{svg}");
    let rad_block = svg.split("<radialGradient").nth(1).expect("radialGradient block");
    let blue_pos = rad_block.find("#1428b4").expect("stop 1.0 blue center in radialGradient");
    let yellow_pos = rad_block.find("#ffff00").expect("stop 0.0 yellow edge in radialGradient");
    assert!(
        blue_pos < yellow_pos,
        "SPHERICAL must place color1 (#1428b4) at center before color0 (#ffff00) at edge:\n{rad_block}"
    );
    assert!(svg.contains("#00ff00"), "expected middle green stop preserved in svg:\n{svg}");
    assert!(svg.contains("stop-opacity=\""), "expected stop-opacity for 50% transparency in svg:\n{svg}");
    assert!(svg.contains("url(#ir_grad_"), "expected path fill referencing gradient def:\n{svg}");

    let png_out = render_file_with_options(
        dxf_path.to_str().unwrap(),
        png_path.to_str().unwrap(),
        "Model",
        false,
        "light",
        None,
        800,
        512,
        None,
        None,
        false,
        &[],
        None,
    )
    .expect("render png");
    assert!(png_out.ok);
    assert!(png_out.drawn_primitives >= 2);
}
