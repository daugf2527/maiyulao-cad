use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_maiyulao-cad")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

fn eval_js(workspace: &Path, code: &str) -> Value {
    let out = Command::new(bin())
        .args([
            "eval",
            "--workspace",
            &workspace.to_string_lossy(),
            "--code",
            code,
        ])
        .output()
        .expect("run eval");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "eval failed:\nstdout: {stdout}\nstderr: {stderr}"
    );
    serde_json::from_str(&stdout).expect("parse eval json")
}

#[test]
fn third_party_flattened_pdf_recovers_all_dimensions_auto_scale_and_all_blocks_even_layerless() {
    let td = tempfile::tempdir().expect("tempdir");
    let sample = repo_root().join("examples/apartment.json");
    let apt_dwg = td.path().join("apartment.dwg");

    // 1) Create reference apartment.dwg (6 dimensions, 3 block definitions, 13 inserts, 72.000 m^2)
    let cp = Command::new(bin())
        .args([
            "annotate",
            "--create",
            &sample.to_string_lossy(),
            "-o",
            &apt_dwg.to_string_lossy(),
            "--json",
        ])
        .output()
        .expect("create apartment.dwg");
    assert!(cp.status.success());

    // 2) Also build a completely LAYERLESS ("0") version of apartment.json to simulate a worst-case
    //    third-party plotter PDF with NO OCG layers, NO /VP metadata, NO "1:100" scale note, and NO Form XObjects!
    let mut flat_spec: Value =
        serde_json::from_str(&fs::read_to_string(&sample).expect("read apartment.json"))
            .expect("parse apartment.json");
    if let Some(blks) = flat_spec["blocks"].as_array_mut() {
        for b in blks {
            if let Some(ents) = b["entities"].as_array_mut() {
                for e in ents {
                    e["layer"] = Value::String("0".to_string());
                }
            }
        }
    }
    if let Some(ents) = flat_spec["entities"].as_array_mut() {
        for e in ents {
            e["layer"] = Value::String("0".to_string());
        }
    }
    let layerless_json = td.path().join("layerless_apt.json");
    let layerless_dwg = td.path().join("layerless_apt.dwg");
    fs::write(
        &layerless_json,
        serde_json::to_string_pretty(&flat_spec).unwrap(),
    )
    .unwrap();
    let cp2 = Command::new(bin())
        .args([
            "annotate",
            "--create",
            &layerless_json.to_string_lossy(),
            "-o",
            &layerless_dwg.to_string_lossy(),
            "--json",
        ])
        .output()
        .expect("create layerless_apt.dwg");
    assert!(cp2.status.success());

    let res = eval_js(
        td.path(),
        r#"
        // Export both to pure vector PDF (note: origin/main PDF has NO /VP and NO "1:100" text)
        cad.render("apartment.dwg", "apartment_flat.pdf");
        cad.render("layerless_apt.dwg", "layerless_flat.pdf");

        // A) Layered flattened PDF -> DWG with `{ mode: "recover" }` and ZERO explicit scale!
        const impLayered = cad.importPdf("apartment_flat.pdf", "recovered_layered.dwg", {
            mode: "recover"
        });
        const areaLayered = cad.measure("recovered_layered.dwg", { layer: "AREA", loops: true });
        const mLayered = cad.measure("recovered_layered.dwg", {});
        const dimsLayered = cad.query("recovered_layered.dwg", { type: "DIMENSION" });
        const insLayered = cad.query("recovered_layered.dwg", { type: "INSERT" });

        // B) Worst-case LAYERLESS ("0") flattened PDF -> DWG with `{ mode: "recover" }`!
        const impLayerless = cad.importPdf("layerless_flat.pdf", "recovered_layerless.dwg", {
            mode: "recover"
        });
        const dimsLayerless = cad.query("recovered_layerless.dwg", { type: "DIMENSION" });
        const insLayerless = cad.query("recovered_layerless.dwg", { type: "INSERT" });

        return {
            impLayered,
            areaLayered_m2: areaLayered.total_net_area_m2,
            areaLayered_conf: areaLayered.area_m2_confidence,
            cal_n_dims: mLayered.calibrated_scale ? mLayered.calibrated_scale.n_dims : 0,
            dims_layered_cnt: dimsLayered.entities.length,
            ins_layered_cnt: insLayered.instances.length,
            impLayerless,
            dims_layerless_cnt: dimsLayerless.entities.length,
            ins_layerless_cnt: insLayerless.instances.length,
        };
        "#,
    )["result"]
        .clone();

    // 1) Dimension-driven auto-scale + 6/6 native DIMENSIONs + 13/13 block INSERTs on layered PDF
    assert_eq!(res["impLayered"]["scale_source"], "dimension_consensus");
    assert_eq!(res["impLayered"]["insertion_units"], 4);
    assert_eq!(
        res["impLayered"]["recover_report"]["dimensions_recovered"],
        6,
        "expected 6/6 recovered dimensions: {:?}",
        res["impLayered"]
    );
    assert_eq!(res["dims_layered_cnt"], 6);
    assert_eq!(res["cal_n_dims"], 6);
    let area_m2 = res["areaLayered_m2"].as_f64().expect("verified area_m2");
    assert!(
        (area_m2 - 72.0).abs() < 0.02,
        "expected 72.000 m^2 from dimension-calibrated PDF->DWG, got {area_m2}"
    );
    assert_eq!(res["areaLayered_conf"], "verified");
    assert_eq!(
        res["impLayered"]["recover_report"]["blocks_recovered"], 3,
        "expected 3 block definitions (Door900, Window1800, Chair): {:?}",
        res["impLayered"]["recover_report"]
    );
    assert_eq!(
        res["ins_layered_cnt"], 13,
        "expected 13 block INSERTs (3 doors + 5 windows + 5 chairs): {:?}",
        res["impLayered"]["recover_report"]
    );

    // 2) Even on the completely LAYERLESS ("0") flattened PDF, Anchor-OBB + Dimension Grammar
    //    recovers 6/6 native DIMENSIONs and 13/13 block INSERTs!
    assert_eq!(res["impLayerless"]["scale_source"], "dimension_consensus");
    assert_eq!(res["dims_layerless_cnt"], 6);
    assert_eq!(res["ins_layerless_cnt"], 13);

    // 3) Real 48k-entity architectural engineering drawing (`canteen.dwg`, 28 `_ArchTick` dimensions
    //    + hundreds of repeated blocks) recovers both native DIMENSIONs and repeated block INSERTs!
    let canteen_src = repo_root().join("tests/fixtures/public_dwgs/canteen.dwg");
    if canteen_src.is_file() {
        fs::copy(&canteen_src, td.path().join("canteen.dwg")).expect("copy canteen.dwg");
        let c_res = eval_js(
            td.path(),
            r#"
            cad.render("canteen.dwg", "canteen_flat.pdf");
            return cad.importPdf("canteen_flat.pdf", "canteen_rec.dwg", { mode: "recover" });
            "#,
        )["result"]
            .clone();
        assert_eq!(c_res["scale_source"], "dimension_consensus");
        assert!(
            c_res["recover_report"]["dimensions_recovered"]
                .as_u64()
                .unwrap_or(0)
                >= 20,
            "expected >=20 recovered _ArchTick dimensions on canteen.pdf: {:?}",
            c_res["recover_report"]
        );
        assert!(
            c_res["recover_report"]["inserts_recovered"]
                .as_u64()
                .unwrap_or(0)
                >= 500,
            "expected >=500 recovered block INSERTs on canteen.pdf: {:?}",
            c_res["recover_report"]
        );
    }
}

#[test]
fn negative_falsification_leaders_axis_bubbles_elevations_stairs_and_multiscale_abstain() {
    let td = tempfile::tempdir().expect("tempdir");

    let res = eval_js(
        td.path(),
        r#"
        // Build a synthetic drawing packed with classic false-positive traps:
        // 1) Single-arrow LEADER pointing to numeric note "1200"
        // 2) Axis bubble circle enclosing "1" and "2"
        // 3) 90-degree right-isosceles elevation triangle `▽` with "+3.600"
        // 4) 8 parallel staircase tread lines
        // 5) Bimodal multi-scale dimensions: two 1:100 dims (50mm -> "5000") + two 1:20 dims (50mm -> "1000")
        const d = new cad.Drawing({ units: "mm" });

        // Trap 1: Single-arrow leader (1 solid arrow + dogleg + "1200" text, NO opposing arrow)
        d.hatch([[10, 200], [13, 200.6], [13, 199.4]], { pattern: "SOLID" });
        d.line(13, 200, 30, 215);
        d.line(30, 215, 45, 215);
        d.text(46, 214, "1200", { height: 3.5 });

        // Trap 2: Axis bubbles (circle r=4 with "1" and "2")
        d.circle(10, 160, 4);
        d.text(9, 158.5, "1", { height: 3.5 });
        d.circle(60, 160, 4);
        d.text(59, 158.5, "2", { height: 3.5 });
        d.line(14, 160, 56, 160);

        // Trap 3: 90-degree elevation mark `▽` + "+3.600"
        d.hatch([[80, 160], [77, 163], [83, 163]], { pattern: "SOLID" });
        d.line(77, 163, 95, 163);
        d.text(84, 164, "+3.600", { height: 3.0 });

        // Trap 4: 8 parallel stair treads (must NOT become 8 block INSERTs!)
        for (let i = 0; i < 8; i++) {
            d.line(120, 140 + i * 4, 150, 140 + i * 4);
        }

        d.save("traps_only.dwg");
        cad.render("traps_only.dwg", "traps_only.pdf");
        const impTraps = cad.importPdf("traps_only.pdf", "traps_back.dwg", {
            scale: "paper",
            mode: "recover"
        });

        // Trap 5: Bimodal multi-scale sheet (two 1:100 exploded dims + two 1:20 exploded dims)
        const ms = new cad.Drawing({ units: "mm" });
        function drawExplodedDim(x0, x1, y, label) {
            ms.line(x0, y - 8, x0, y + 2);
            ms.line(x1, y - 8, x1, y + 2);
            ms.hatch([[x0, y], [x0 + 3, y + 0.5], [x0 + 3, y - 0.5]], { pattern: "SOLID" });
            ms.hatch([[x1, y], [x1 - 3, y + 0.5], [x1 - 3, y - 0.5]], { pattern: "SOLID" });
            ms.line(x0 + 3, y, x1 - 3, y);
            ms.text(0.5 * (x0 + x1) - 4, y + 1.5, label, { height: 3.0 });
        }
        // Two 1:100 dimensions (span 50 -> "5000", span 60 -> "6000")
        drawExplodedDim(10, 60, 30, "5000");
        drawExplodedDim(80, 140, 30, "6000");
        // Two 1:20 detail dimensions (span 50 -> "1000", span 60 -> "1200")
        drawExplodedDim(10, 60, 80, "1000");
        drawExplodedDim(80, 140, 80, "1200");

        ms.save("multiscale.dwg");
        cad.render("multiscale.dwg", "multiscale.pdf");
        const impMulti = cad.importPdf("multiscale.pdf", "multiscale_back.dwg", {
            mode: "recover"
        });

        return { impTraps, impMulti };
        "#,
    )["result"]
        .clone();

    // Zero false-positive dimensions or blocks on leaders, axis bubbles, elevations, and stairs!
    assert_eq!(
        res["impTraps"]["recover_report"]["dimensions_recovered"], 0,
        "false-positive dimension on traps: {:?}",
        res["impTraps"]
    );
    assert_eq!(
        res["impTraps"]["recover_report"]["blocks_recovered"], 0,
        "false-positive block on parallel stair treads: {:?}",
        res["impTraps"]
    );

    // Bimodal multi-scale sheet must abstain from global scale calibration!
    assert_eq!(
        res["impMulti"]["scale_source"], "multi_scale_pdf_uncalibrated",
        "expected bimodal multi-scale sheet to abstain: {:?}",
        res["impMulti"]
    );
    assert!(res["impMulti"]["scale_ratio"].is_null());
    assert_eq!(res["impMulti"]["insertion_units"], 0);
}
