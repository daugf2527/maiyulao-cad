#![cfg(feature = "cli")]
//! Python's native JSON dispatch must treat "all" as a selector across layouts (#1835).

use _rust_core::command_dispatch::{self, Pyo3QueryOpts, Pyo3StatsOpts};
use acadrust::{entities::Line, CadDocument, DxfWriter, EntityType};
use serde_json::Value;

pub mod support;

#[test]
fn python_all_layouts_keeps_model_and_paper_separate() {
    let tmp = support::hermetic_tempdir();
    let dxf = tmp.path().join("two_layouts.dxf");
    let mut doc = CadDocument::new();
    let line = |x, y| EntityType::Line(Line::from_coords(0., 0., 0., x, y, 0.));
    doc.add_entity(line(3., 4.)).unwrap();
    doc.add_paper_space_entity(line(5., 12.)).unwrap();
    DxfWriter::new(&doc).write_to_file(&dxf).unwrap();

    let path = support::path_str(&dxf);
    let layout = "all";
    let parse = |json: String| serde_json::from_str::<Value>(&json).unwrap();
    let inspect = parse(
        command_dispatch::pyo3_inspect_json(path, layout, true, false)
            .unwrap()
            .0,
    );
    let audit = parse(command_dispatch::pyo3_audit_json(path, layout, true, None).unwrap());
    let stats = Pyo3StatsOpts {
        path,
        layout,
        auto_rotate: true,
        layer_filter: None,
        region_bbox: None,
        unit: None,
        scale: None,
        include_nonplot_layers: false,
        gap_tol: None,
        include_occluded: false,
        source: None,
    };
    let measure = parse(command_dispatch::pyo3_stats_json(&stats).unwrap().0);
    let opts = Pyo3QueryOpts {
        path,
        layout,
        bbox: None,
        layers: &[],
        types: &["LINE".to_string()],
        block_name: None,
        include_points: false,
        limit: 2,
        auto_rotate: true,
        offset: 0,
        include_occluded: false,
        source: None,
        count_only: false,
        group_by: None,
        suggest_links: None,
        dependencies: None,
        include_blocks: false,
        include_properties: false,
    };
    let query = parse(command_dispatch::pyo3_query_json(&opts).unwrap());
    for (body, key, name) in [
        (&inspect, "layouts_inspected", "active_layout"),
        (&audit, "layouts_data", "active_layout"),
        (&measure, "layouts_data", "active_layout"),
        (&query, "entities", "layout"),
    ] {
        assert_eq!(body["layout_count"], 2);
        assert_eq!(body["active_layout"], "all");
        let rows = body[key].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for tab in ["Model", "Layout1"] {
            assert!(
                rows.iter().any(|row| row[name] == tab),
                "{key} missing {tab}"
            );
        }
    }

    let page = parse(
        command_dispatch::pyo3_query_json(&Pyo3QueryOpts {
            offset: 1,
            limit: 1,
            ..opts
        })
        .unwrap(),
    );
    assert_eq!(page["total"], 2);
    assert_eq!(page["entities"], serde_json::json!([query["entities"][1]]));

    // Model units and paper units must never be summed together.
    assert_eq!(measure["total_linear_length"], Value::Null);
    for row in measure["layouts_data"].as_array().unwrap() {
        let expected = if row["active_layout"] == "Model" {
            5.0
        } else {
            13.0
        };
        assert_eq!(row["total_linear_length"], expected);
    }
    assert!(command_dispatch::pyo3_query_json(&Pyo3QueryOpts {
        count_only: true,
        ..opts
    })
    .is_err());
}
