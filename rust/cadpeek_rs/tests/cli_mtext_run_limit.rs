#![cfg(feature = "cli")]
//! Never publish the partial extent of an MTEXT that exceeds the run budget.

use acadrust::{entities::MText, CadDocument, DxfWriter, EntityType, Vector3};
use serde_json::Value;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir};

fn styled_label(runs: usize) -> MText {
    let value = (0..runs)
        .map(|i| if i % 2 == 0 { r"{\C1;A}" } else { r"{\C2;A}" })
        .collect::<String>();
    MText::with_value(value, Vector3::ZERO).with_height(1.)
}

#[test]
fn incomplete_mtext_is_rejected_before_spatial_filtering() {
    let ws = hermetic_tempdir();
    for runs in [8192, 8193, 12000] {
        let mut doc = CadDocument::new();
        let m = styled_label(runs);
        doc.add_entity(EntityType::MText(Box::new(m))).unwrap();
        let path = ws.path().join(format!("runs-{runs}.dxf"));
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        for (verb, tail) in [("query", false), ("query", true), ("inspect", false)] {
            let mut cmd = hermetic_cmd();
            cmd.arg(verb).arg(&path).arg("--json");
            if tail {
                cmd.args(["--bbox", "5200,-2,6200,2"]);
            }
            let out = cmd.output().unwrap();
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            if runs == 8192 {
                assert!(out.status.success(), "{verb} at limit");
                if verb == "query" && !tail {
                    assert_eq!(data["entities"][0]["text"].as_str().unwrap().len(), runs);
                }
            } else {
                assert!(
                    !out.status.success(),
                    "{verb} with {runs} runs (tail = {tail})"
                );
                let message = data["message"].as_str().unwrap_or_default();
                assert!(
                    message.contains("ResourceLimit") && message.contains("MTEXT"),
                    "{message}"
                );
            }
        }
    }
}

#[test]
fn xref_limit_does_not_silently_drop_the_entire_attachment() {
    use acadrust::{entities::{Insert, Text}, tables::BlockRecord};

    let ws = hermetic_tempdir();
    for runs in [8192, 8193] {
        let mut child = CadDocument::new();
        let label = Text::with_value("XREF_OK", Vector3::new(0., 10., 0.)).with_height(1.);
        child.add_entity(EntityType::Text(Box::new(label))).unwrap();
        child.add_entity(EntityType::MText(Box::new(styled_label(runs)))).unwrap();
        let name = format!("child-{runs}.dxf");
        DxfWriter::new(&child).write_to_file(ws.path().join(&name)).unwrap();

        let mut host = CadDocument::new();
        let mut block = BlockRecord::new("CHILD");
        block.flags.is_xref = true;
        block.xref_path = name;
        host.block_records.add(block).unwrap();
        let insert = Insert::new("CHILD", Vector3::new(20., 0., 0.));
        host.add_entity(EntityType::Insert(Box::new(insert))).unwrap();
        let path = ws.path().join(format!("host-{runs}.dxf"));
        DxfWriter::new(&host).write_to_file(&path).unwrap();

        for verb in ["query", "inspect"] {
            let out = hermetic_cmd().arg(verb).arg(&path).arg("--json").output().unwrap();
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            if runs == 8192 {
                assert!(out.status.success(), "{verb}");
                let rows = if verb == "query" { &data["entities"] } else { &data["inspect"]["texts"] };
                assert!(rows.as_array().unwrap().iter().any(|row| row["text"] == "XREF_OK"));
            } else {
                assert!(!out.status.success(), "{verb} silently accepted incomplete XREF");
                assert_eq!(data["error_code"], "RESOURCE_LIMIT");
            }
        }
    }
}

fn dimension_doc(runs: usize) -> CadDocument {
    use acadrust::entities::{Dimension, DimensionLinear, Line};
    use acadrust::tables::BlockRecord;

    let mut doc = CadDocument::new();
    let mut block = BlockRecord::new("*D1");
    block.handle = doc.allocate_handle();
    block.block_entity_handle = doc.allocate_handle();
    block.block_end_handle = doc.allocate_handle();
    block.flags.anonymous = true;
    let owner = block.handle;
    doc.block_records.add(block).unwrap();
    let mut line = Line::from_coords(0., 0., 0., 10., 1., 0.);
    line.common.owner_handle = owner;
    doc.add_entity(EntityType::Line(line)).unwrap();
    let mut label = styled_label(runs);
    label.common.owner_handle = owner;
    doc.add_entity(EntityType::MText(Box::new(label))).unwrap();
    let mut dim = DimensionLinear::horizontal(Vector3::ZERO, Vector3::new(10., 0., 0.));
    dim.base.block_name = "*D1".into();
    doc.add_entity(EntityType::Dimension(Box::new(Dimension::Linear(dim))))
        .unwrap();
    doc
}

#[test]
fn dimension_graphics_must_not_omit_a_run_limited_label() {
    let ws = hermetic_tempdir();
    for runs in [8192, 8193, 12000] {
        let path = ws.path().join(format!("dimension-{runs}.dxf"));
        DxfWriter::new(&dimension_doc(runs))
            .write_to_file(&path)
            .unwrap();
        for verb in ["query", "inspect"] {
            let out = hermetic_cmd()
                .arg(verb)
                .arg(&path)
                .arg("--json")
                .output()
                .unwrap();
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            if runs == 8192 {
                assert!(out.status.success(), "{verb} at limit");
                let max_x = if verb == "query" {
                    &data["entities"][0]["bbox"][2]
                } else {
                    &data["inspect"]["extents_bbox"]["xmax"]
                };
                assert!(max_x.as_f64().is_some_and(|x| x > 1000.), "{verb} {max_x}");
            } else {
                assert!(!out.status.success(), "{verb} with {runs} runs");
                assert_eq!(data["error_code"], "RESOURCE_LIMIT");
            }
        }
    }
}

#[test]
fn summary_does_not_publish_the_remaining_line_as_the_whole_extent() {
    use acadrust::entities::Line;
    let ws = hermetic_tempdir();
    for runs in [8192, 8193, 12000] {
        for dimension in [false, true] {
            let mut doc = if dimension {
                dimension_doc(runs)
            } else {
                let mut doc = CadDocument::new();
                doc.add_entity(EntityType::MText(Box::new(styled_label(runs))))
                    .unwrap();
                doc
            };
            let line = Line::from_coords(0., 0., 0., 20., 10., 0.);
            doc.add_entity(EntityType::Line(line)).unwrap();
            let name = format!("summary-{dimension}-{runs}.dxf");
            DxfWriter::new(&doc)
                .write_to_file(ws.path().join(&name))
                .unwrap();
            let code = format!("return cad.open('{name}').summary();");
            let out = hermetic_cmd()
                .arg("eval")
                .arg("--workspace")
                .arg(ws.path())
                .args(["--code", &code, "--json"])
                .output()
                .unwrap();
            let data: Value = serde_json::from_slice(&out.stdout).unwrap();
            let summary = &data["result"];
            assert!(out.status.success(), "{name}: {}", data["message"]);
            if runs == 8192 {
                assert!(
                    summary["bbox"][2].as_f64().is_some_and(|x| x > 1000.),
                    "{name}"
                );
            } else {
                assert!(summary["bbox"].is_null(), "{name}");
                let reason = summary["bbox_unavailable_reason"].as_str().unwrap();
                assert!(
                    reason.contains("ResourceLimit") && reason.contains("MTEXT"),
                    "{reason}"
                );
            }
        }
    }
}

#[test]
fn split_cad_rejects_an_unmeasurable_insert_but_not_an_unused_definition() {
    use _rust_core::batch_frames::{write_frame_cad_files, FrameCadExportJob, FrameInfo};
    use acadrust::entities::{Insert, Line};
    use acadrust::tables::BlockRecord;

    for (runs, attached) in [(8192, true), (8193, false), (8193, true)] {
        let ws = hermetic_tempdir();
        let mut doc = CadDocument::new();
        let mut block = BlockRecord::new("LABEL");
        block.handle = doc.allocate_handle();
        block.block_entity_handle = doc.allocate_handle();
        block.block_end_handle = doc.allocate_handle();
        let owner = block.handle;
        doc.block_records.add(block).unwrap();
        let mut line = Line::from_coords(0., 1., 0., 5., 1., 0.);
        line.common.owner_handle = owner;
        doc.add_entity(EntityType::Line(line)).unwrap();
        let mut label = styled_label(runs);
        label.common.owner_handle = owner;
        doc.add_entity(EntityType::MText(Box::new(label))).unwrap();
        doc.add_entity(EntityType::Line(Line::from_coords(
            0., 0., 0., 800., 0., 0.,
        )))
        .unwrap();
        if attached {
            let ins = Insert::new("LABEL", Vector3::new(100., 130., 0.));
            doc.add_entity(EntityType::Insert(Box::new(ins))).unwrap();
        }
        let path = ws.path().join("source.dxf");
        DxfWriter::new(&doc).write_to_file(&path).unwrap();
        let sheet = FrameInfo {
            index: 1,
            bbox: [0., 0., 800., 600.],
            width: 800.,
            height: 600.,
            aspect_ratio: 800. / 600.,
            source: "test".into(),
            layer: "0".into(),
            drawing_no: None,
            drawing_no_source: None,
            drawing_no_confidence: None,
            drawing_title: None,
            text_count: 0,
            table_count: 0,
            dims_count: 0,
            table_titles: vec![],
            table_indices: vec![],
            design_notes: vec![],
            design_note_indices: vec![],
            design_note_counts: Default::default(),
            inferred_scale: None,
            sub_views: vec![],
            sub_views_truncated: false,
            total_sub_views_detected: 0,
            title_block: None,
        };
        let job = FrameCadExportJob {
            path_str: path.to_str().unwrap(),
            layout_arg: "Model",
            ucs_deg: 0.,
            frames: &[sheet],
            export_cad_dir: ws.path().to_str().unwrap(),
            cad_format: "dxf",
        };
        let mut items = Vec::new();
        let result = write_frame_cad_files(&job, &mut items);
        if runs > 8192 && attached {
            assert!(result.unwrap_err().message().contains("MTEXT"));
        } else {
            assert_eq!(result.unwrap(), "dxf");
            assert!(items[0].cad_path.is_some());
        }
    }
}
