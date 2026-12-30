#![cfg(feature = "cli")]
//! A localized model tab still owns model geometry (#1079).
#[path = "support/bounded_cli.rs"]
mod bounded_cli;

use acadrust::{
    entities::{Line, LwPolyline},
    objects::ObjectType,
    types::Vector2,
    CadDocument, DxfWriter, EntityType,
};
use bounded_cli::{hermetic_tempdir, path_str, run_json};
use std::path::Path;

fn write_plan(path: &Path, name: &str) {
    let mut doc = CadDocument::new();
    doc.header.show_model_space = true;
    let corners = [(0., 0.), (100., 0.), (100., 50.), (0., 50.)];
    let mut rect = LwPolyline::from_points(
        corners
            .into_iter()
            .map(|(x, y)| Vector2::new(x, y))
            .collect(),
    );
    rect.close();
    doc.add_entity(EntityType::LwPolyline(rect)).unwrap();
    doc.add_entity(EntityType::Line(Line::from_coords(
        0., 75., 0., 100., 75., 0.,
    )))
    .unwrap();

    // Rename the tab and its dictionary entry, keeping the model block record intact.
    let Some(ObjectType::Dictionary(dict)) =
        doc.objects.get_mut(&doc.header.acad_layout_dict_handle)
    else {
        panic!("missing ACAD_LAYOUT");
    };
    let (_, handle) = dict.remove_entry("Model").unwrap();
    dict.add_entry(name, handle);
    let Some(ObjectType::Layout(layout)) = doc.objects.get_mut(&handle) else {
        panic!("missing model layout");
    };
    layout.name = name.into();
    doc.add_paper_space_entity(EntityType::Line(Line::from_coords(0., 0., 0., 17., 0., 0.)))
        .unwrap();
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn model_measurements_are_independent_of_the_tab_name() {
    let tmp = hermetic_tempdir();
    for (i, name) in ["Model", "Modelo", "模型"].into_iter().enumerate() {
        let path = tmp.path().join(format!("plan_{i}.dxf"));
        write_plan(&path, name);
        let file = path_str(&path);
        let run = |args: &[&str], reason: &str| {
            let result = run_json(args, tmp.path(), args[0]);
            assert_eq!(result["active_layout"], name, "{args:?}");
            assert_eq!(result["layout_selection_reason"], reason, "{args:?}");
            result
        };

        let default = "measure_defaults_to_model_space";
        let measure = run(&["measure", file, "--json"], default);
        let explicit = run(
            &["measure", file, "--layout", name, "--json"],
            "explicit_arg",
        );
        for result in [measure, explicit] {
            assert_eq!(result["total_closed_area"], 5000.0, "{name}");
            assert_eq!(result["units_source"], "insunits", "{name}");
            assert_eq!(result["total_linear_length"], 400.0, "{name}");
            assert_eq!(result["total_net_area"], 5000.0, "{name}");
        }
        let lengths = run(&["measure", file, "--only", "lengths", "--json"], default);
        assert_eq!(lengths["total_linear_length"], 400.0, "{name}");
        let loops = run(&["measure", file, "--loops", "--json"], default);
        assert_eq!(loops["total_net_area"], 5000.0, "{name}");
        assert_eq!(loops["loops"][0]["area"], 5000.0, "{name}");
        let audit = run(&["audit", file, "--json"], default);
        assert_eq!(audit["total_net_area_cad"], 5000.0, "{name}");
        assert!(audit["paper_space_breakdown"].is_null());

        let query = run_json(&["query", file, "--json"], tmp.path(), "query");
        assert_eq!(query["active_layout"], name);
        assert_eq!(query["total"], 2, "{name}");
    }
}

#[test]
fn localized_model_does_not_mix_coordinates_with_paper() {
    let tmp = hermetic_tempdir();
    let path = tmp.path().join("sheets.dxf");
    write_plan(&path, "Modelo");
    let file = path_str(&path);
    let measure = |layout: &str| {
        run_json(
            &["measure", file, "--layout", layout, "--json"],
            tmp.path(),
            layout,
        )
    };
    let model = measure("Model");
    assert_eq!(model["active_layout"], "Modelo");
    assert_eq!(model["total_linear_length"], 400.0);
    let paper = measure("Layout1");
    assert_eq!(paper["area_scope"], "paper_space");
    assert_eq!(paper["total_linear_length"], 17.0);
    let all = measure("all");
    assert_eq!(all["layout_count"], 2);
    assert!(all["total_net_area"].is_null());
    assert!(all["total_linear_length"].is_null());
    assert_eq!(
        all["total_net_area_unavailable_reason"],
        "mixed_layout_coordinate_systems"
    );
}
