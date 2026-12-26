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

fn strip_pdf_vp_key(path: &Path) {
    let mut bytes = fs::read(path).expect("read pdf to strip /VP");
    let mut replaced = 0usize;
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        if &bytes[i..i + 3] == b"/VP"
            && bytes
                .get(i + 3)
                .is_some_and(|b| matches!(b, b' ' | b'[' | b'\n' | b'\r' | b'\t'))
        {
            bytes[i + 2] = b'X';
            replaced += 1;
            i += 3;
        } else {
            i += 1;
        }
    }
    assert!(replaced > 0, "expected /VP key in {}", path.display());
    fs::write(path, bytes).expect("write stripped pdf");
}

fn render_pdf_cli(dwg: &Path, pdf: &Path) {
    let out = Command::new(bin())
        .args([
            "render",
            &dwg.to_string_lossy(),
            "-o",
            &pdf.to_string_lossy(),
            "--json",
        ])
        .output()
        .expect("run render cli");
    assert!(
        out.status.success(),
        "render failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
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

    render_pdf_cli(&apt_dwg, &td.path().join("apartment_flat.pdf"));
    render_pdf_cli(&layerless_dwg, &td.path().join("layerless_flat.pdf"));
    strip_pdf_vp_key(&td.path().join("apartment_flat.pdf"));
    strip_pdf_vp_key(&td.path().join("layerless_flat.pdf"));

    let res = eval_js(
        td.path(),
        r#"
        // A) Third-party flattened PDF (/VP stripped) -> DWG with `{ mode: "recover" }` and ZERO explicit scale!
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
        let canteen_dwg = td.path().join("canteen.dwg");
        let canteen_pdf = td.path().join("canteen_flat.pdf");
        fs::copy(&canteen_src, &canteen_dwg).expect("copy canteen.dwg");
        render_pdf_cli(&canteen_dwg, &canteen_pdf);
        strip_pdf_vp_key(&canteen_pdf);
        let c_res = eval_js(
            td.path(),
            r#"
            return cad.importPdf("canteen_flat.pdf", "canteen_rec.dwg", { mode: "recover" });
            "#,
        )["result"]
            .clone();
        assert_eq!(c_res["scale_source"], "dimension_consensus");
        assert!(
            c_res["recover_report"]["dimensions_recovered"]
                .as_u64()
                .unwrap_or(0)
                >= 26,
            "expected >=26 recovered _ArchTick dimensions on canteen.pdf: {:?}",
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
fn stacked_tick_chains_require_measurement_text_on_the_selected_span() {
    let td = tempfile::tempdir().unwrap();
    let results = eval_js(
        td.path(),
        r#"
        function stacked(name, total) {
            const d = new cad.Drawing({ units: "mm" });
            function tick(x, y) {
                d.hatch([[x-1.6,y-1.4], [x-1.4,y-1.6], [x+1.6,y+1.4], [x+1.4,y+1.6]],
                        { pattern: "SOLID" });
            }
            function span(a, b, y, label) {
                d.line(a-2, y, b+2, y);
                d.line(a, y-2, a, y+12);
                d.line(b, y-2, b, y+12);
                tick(a, y);
                tick(b, y);
                if (label) d.text((a+b)/2-2, y+0.5, label, { height: 3 });
            }
            for (let x = 0; x < 120; x += 40) span(x, x+40, 10, "40");
            span(0, 120, 0, total);
            d.save(name + ".dwg");
            cad.render(name + ".dwg", name + ".pdf");
            const out = name + "_rec.dwg";
            cad.importPdf(name + ".pdf", out, { mode: "recover" });
            return cad.query(out, { type: "DIMENSION" }).entities.map(e => e.text).sort();
        }
        return [stacked("labeled", "120"), stacked("unlabeled", "")];
        "#,
    );
    assert_eq!(results["result"][0], serde_json::json!(["120", "40", "40", "40"]));
    assert_eq!(results["result"][1], serde_json::json!(["40", "40", "40"]));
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
        return {};
        "#,
    );
    let _ = res;
    render_pdf_cli(
        &td.path().join("multiscale.dwg"),
        &td.path().join("multiscale.pdf"),
    );
    strip_pdf_vp_key(&td.path().join("multiscale.pdf"));

    let res = eval_js(
        td.path(),
        r#"
        const impTraps = cad.importPdf("traps_only.pdf", "traps_back.dwg", {
            scale: "paper",
            mode: "recover"
        });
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

fn write_minimal_raster_pdf(path: &Path) {
    let objects: Vec<Vec<u8>> = vec![
        b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec(),
        b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_vec(),
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n".to_vec(),
        b"4 0 obj\n<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 3 >>\nstream\n\xff\x00\x00\nendstream\nendobj\n".to_vec(),
        b"5 0 obj\n<< /Length 26 >>\nstream\nq 200 0 0 200 0 0 cm /Im0 Do Q\nendstream\nendobj\n".to_vec(),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    for obj in &objects {
        offsets.push(pdf.len());
        pdf.extend_from_slice(obj);
    }
    let xref_pos = pdf.len();
    pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for off in &offsets[1..] {
        pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    fs::write(path, pdf).expect("write minimal raster pdf");
}

#[test]
fn ai_handoff_closes_all_four_limits_via_edit_transaction_api() {
    let td = tempfile::tempdir().expect("tempdir");
    write_minimal_raster_pdf(&td.path().join("scan_only.pdf"));

    let res = eval_js(
        td.path(),
        r#"
        // Build a zero-text flattened drawing containing all vector AI-handoff scenarios:
        // L1a) 3 repeated doors (arc + leaf line -> recovered as PDF_BLK_1)
        // L1b) 1 singleton North Arrow symbol (circle + 3 lines -> k=1 candidate)
        // L2)  3 horizontal lines terminating flush on the right border (x = 280)
        // L3)  200+ glyph-sized vertical strokes clustered together (zero text -> stroked_text_suspected)
        const d = new cad.Drawing({ units: "mm" });

        // L1a: 3 doors (r=10, outside glyph-stroke max length of 8mm)
        for (let i = 0; i < 3; i++) {
            const ox = 20 + i * 35;
            d.arc(ox, 120, 10, 0, 90);
            d.line(ox, 120, ox, 130);
        }

        // L1b: 1 singleton North Arrow (circle + cross + arrow lines, disjoint from doors/text)
        d.circle(200, 120, 12);
        d.line(200, 108, 200, 132);
        d.line(200, 132, 194, 124);
        d.line(200, 132, 206, 124);

        // L2: 3 horizontal lines flush against the rightmost x = 280 boundary
        d.line(230, 30, 280, 30);
        d.line(230, 50, 280, 50);
        d.line(230, 70, 280, 70);

        // L3: 210 disjoint glyph-sized strokes at varied angles/lengths (non-collinear, non-repeated)
        // clustered into 1 stroked-text ROI (zero text -> stroked_text_suspected)
        for (let row = 0; row < 3; row++) {
            for (let col = 0; col < 70; col++) {
                const i = row * 70 + col;
                const cx = 20 + col * 1.1;
                const cy = 20 + row * 4.5;
                const half = 1.1 + (i % 7) * 0.2;
                const ang = ((i * 37) % 180) * Math.PI / 180;
                const dx = Math.cos(ang) * half;
                const dy = Math.sin(ang) * half;
                d.line(cx - dx, cy - dy, cx + dx, cy + dy);
            }
        }

        d.save("handoff_src.dwg");
        cad.render("handoff_src.dwg", "handoff_flat.pdf");

        const imp = cad.importPdf("handoff_flat.pdf", "handoff_rec.dwg", { mode: "recover" });
        const tasks = imp.ai_handoff ? imp.ai_handoff.tasks : [];
        const renameTask = tasks.find(t => t.kind === "rename_block");
        const singletonTask = tasks.find(t => t.kind === "blockify_singleton");
        const clippedTask = tasks.find(t => t.kind === "complete_clipped_geometry");
        const ocrTask = tasks.find(t => t.kind === "ocr_stroked_text");

        // Crop-render one ROI PNG exactly as a VLM agent would
        if (renameTask) {
            cad.render("handoff_rec.dwg", "crop_block.png", {
                bbox: renameTask.crop_bbox,
                max_px: 600
            });
        }

        // L4: pure scanned raster PDF triggers structured ai_handoff inside CoachError.detail
        let rasterErr = null;
        try {
            cad.importPdf("scan_only.pdf", "scan_out.dwg");
        } catch (e) {
            rasterErr = { code: e.code, detail: e.detail };
        }

        // Execute one atomic EditTransaction closing L1a, L1b, L2, and L3 back into DWG
        const doc = cad.open("handoff_rec.dwg");
        const tx = doc.beginEdit();
        if (renameTask) {
            tx.renameBlock(renameTask.block_name, "Door900");
        }
        if (singletonTask) {
            tx.blockify("NorthArrow", singletonTask.handles, {
                base_point: singletonTask.centroid
            });
        }
        if (ocrTask) {
            tx.replaceStrokesWithText(
                ocrTask.handles,
                ocrTask.insert_at[0],
                ocrTask.insert_at[1],
                "客厅",
                { height: ocrTask.estimated_height, layer: ocrTask.layer }
            );
        }
        if (clippedTask) {
            tx.line(280, 30, 300, 30);
        }
        const editRes = tx.commit("handoff_final.dwg");

        const insFinal = cad.query("handoff_final.dwg", { type: "INSERT" });
        const txtFinal = cad.query("handoff_final.dwg", { type: "TEXT" });
        const lineFinal = cad.query("handoff_final.dwg", { type: "LINE" });
        const rawLineFinal = cad.open("handoff_final.dwg").rawEntities({ type: "LINE" });

        return {
            needs_ai: imp.ai_handoff ? imp.ai_handoff.needs_ai : false,
            summary: imp.ai_handoff ? imp.ai_handoff.summary : {},
            has_rename: !!renameTask,
            has_singleton: !!singletonTask,
            has_clipped: !!clippedTask,
            has_ocr: !!ocrTask,
            ocr_stroke_count: ocrTask ? ocrTask.stroke_count : 0,
            rasterErr,
            edit_ok: editRes.ok,
            readback_verified: editRes.readback_verified,
            door_inserts: insFinal.instances.filter(x => x.block_name === "Door900").length,
            arrow_inserts: insFinal.instances.filter(x => x.block_name === "NorthArrow").length,
            texts: txtFinal.entities.map(t => t.text),
            remaining_lines: lineFinal.entities.length,
            raw_remaining_lines: rawLineFinal.length,
        };
        "#,
    )["result"]
        .clone();

    assert_eq!(res["needs_ai"], true, "res={res}");
    assert_eq!(res["has_rename"], true, "missing rename_block task: {res}");
    assert_eq!(
        res["has_singleton"], true,
        "missing blockify_singleton task: {res}"
    );
    assert_eq!(
        res["has_clipped"], true,
        "missing complete_clipped_geometry task: {res}"
    );
    assert_eq!(res["has_ocr"], true, "missing ocr_stroked_text task: {res}");
    assert!(
        res["ocr_stroke_count"].as_u64().unwrap_or(0) >= 200,
        "expected >=200 strokes in OCR ROI: {res}"
    );
    assert_eq!(
        res["rasterErr"]["code"], "RASTER_ONLY_HANDOFF_TO_VLM",
        "raster error mismatch: {res}"
    );
    assert_eq!(
        res["rasterErr"]["detail"]["ai_handoff"]["tasks"][0]["kind"],
        "trace_raster_underlay",
        "missing raster ai_handoff task: {res}"
    );

    let crop_meta = fs::metadata(td.path().join("crop_block.png")).expect("crop_block.png exists");
    assert!(crop_meta.len() > 200, "crop PNG too small: {}", crop_meta.len());

    assert_eq!(res["edit_ok"], true, "edit failed: {res}");
    assert_eq!(res["readback_verified"], true, "readback failed: {res}");
    assert_eq!(res["door_inserts"], 3, "expected 3 Door900 inserts: {res}");
    assert_eq!(
        res["arrow_inserts"], 1,
        "expected 1 NorthArrow insert: {res}"
    );
    assert_eq!(
        res["texts"],
        serde_json::json!(["客厅"]),
        "expected replaced Unicode text '客厅': {res}"
    );
    // ModelSpace keeps only the 3 right-border lines + 1 AI-extended line (all 210 strokes removed
    // and all 3 NorthArrow lines absorbed into the NorthArrow block definition).
    assert_eq!(
        res["raw_remaining_lines"], 4,
        "expected 210 strokes + arrow lines removed/absorbed from ModelSpace, leaving 4 raw lines: {res}"
    );
    // Expanded query sees 4 ModelSpace lines + 3 Door900 lines + 3 NorthArrow lines = 10.
    assert_eq!(
        res["remaining_lines"], 10,
        "expected 10 expanded lines (4 raw + 3 Door900 + 3 NorthArrow): {res}"
    );
}

#[test]
fn all_14_public_corpus_dwgs_plus_apartment_roundtrip_via_pdf_cleanly() {
    let td = tempfile::tempdir().expect("tempdir");
    let pub_dir = repo_root().join("tests/fixtures/public_dwgs");
    let dst_pub = td.path().join("public_dwgs");
    fs::create_dir_all(dst_pub.join("xref_office")).expect("mkdir xref_office");
    for entry in [
        "ACadSharp_geoloc.dwg",
        "architectural_example-imperial.dwg",
        "blocks_and_tables_-_metric.dwg",
        "canteen.dwg",
        "lineweights.dwg",
        "map-of-uae.dwg",
        "mechanical_example-imperial.dwg",
        "plot_screening_and_fill_patterns.dwg",
        "sample_AC1015.dwg",
        "sample_AC1018.dwg",
        "title_block-iso.dwg",
        "xref_office/Landscaping_REV1.dwg",
        "xref_office/new-office-layout-with-xref.dwg",
        "xref_office/title-block.dwg",
    ] {
        fs::copy(pub_dir.join(entry), dst_pub.join(entry)).expect(entry);
    }

    let apt_dwg = td.path().join("apartment.dwg");
    let cp = Command::new(bin())
        .args([
            "annotate",
            "--create",
            &repo_root().join("examples/apartment.json").to_string_lossy(),
            "-o",
            &apt_dwg.to_string_lossy(),
            "--json",
        ])
        .output()
        .expect("create apartment.dwg");
    assert!(cp.status.success());

    let res = eval_js(
        td.path(),
        r#"
        let emptyErr = null;
        try {
            cad.render("public_dwgs/ACadSharp_geoloc.dwg", "empty.pdf");
        } catch (e) {
            emptyErr = (e.code ? e.code + ": " : "") + String(e.message || e);
        }

        const items = [
            { name: "apartment", src: "apartment.dwg", model: true },
            { name: "architectural_example-imperial", src: "public_dwgs/architectural_example-imperial.dwg", model: true },
            { name: "canteen", src: "public_dwgs/canteen.dwg", model: true },
            { name: "map-of-uae", src: "public_dwgs/map-of-uae.dwg", model: true },
            { name: "mechanical_example-imperial", src: "public_dwgs/mechanical_example-imperial.dwg", model: true },
            { name: "sample_AC1015", src: "public_dwgs/sample_AC1015.dwg", model: true },
            { name: "sample_AC1018", src: "public_dwgs/sample_AC1018.dwg", model: true },
            { name: "title_block-iso", src: "public_dwgs/title_block-iso.dwg", model: true },
            { name: "Landscaping_REV1", src: "public_dwgs/xref_office/Landscaping_REV1.dwg", model: true },
            { name: "new-office-layout-with-xref", src: "public_dwgs/xref_office/new-office-layout-with-xref.dwg", model: true },
            { name: "title-block", src: "public_dwgs/xref_office/title-block.dwg", model: true },
            { name: "blocks_and_tables_-_metric", src: "public_dwgs/blocks_and_tables_-_metric.dwg", model: false },
            { name: "lineweights", src: "public_dwgs/lineweights.dwg", model: false },
            { name: "plot_screening_and_fill_patterns", src: "public_dwgs/plot_screening_and_fill_patterns.dwg", model: false },
        ];

        const rows = [];
        for (const it of items) {
            const pdf = it.name + ".pdf";
            const out = it.name + "_rec.dwg";
            cad.render(it.src, pdf);
            const imp = cad.importPdf(pdf, out, { mode: "recover" });
            const row = {
                name: it.name,
                model: it.model,
                ok: imp.ok,
                scale_source: imp.scale_source,
                scale_ratio: imp.scale_ratio,
                insertion_units: imp.insertion_units,
                unsupported_shadings: imp.unsupported_shadings,
                unsupported_patterns: imp.unsupported_patterns,
                dims_rec: imp.recover_report ? imp.recover_report.dimensions_recovered : 0,
                inserts_rec: imp.recover_report ? imp.recover_report.inserts_recovered : 0,
                blocks_rec: imp.recover_report ? imp.recover_report.blocks_recovered : 0,
            };
            if (it.name === "canteen") {
                const labels = path => cad.query(path, { type: "DIMENSION" }).entities.map(e => e.text);
                row.original_labels = labels(it.src);
                row.restored_labels = labels(out);
            }
            if (it.name === "title_block-iso") {
                const srcM = cad.measure(it.src, { layout: "Model", unit: "mm" });
                const rtM = cad.measure(out, { layout: "Model", unit: "mm" });
                row.src_area_m2 = srcM.total_net_area_m2;
                row.rt_area_m2 = rtM.total_net_area_m2;
            }
            rows.push(row);
        }
        return { emptyErr, rows };
        "#,
    )["result"]
        .clone();

    let empty_err = res["emptyErr"].as_str().unwrap_or("");
    assert!(
        empty_err.contains("EMPTY_DRAWING") || empty_err.contains("EmptyFile"),
        "expected EMPTY_DRAWING for geoloc empty dwg, got: {empty_err}"
    );
    let rows = res["rows"].as_array().expect("rows array");
    assert_eq!(rows.len(), 14);
    for row in rows {
        let name = row["name"].as_str().unwrap();
        assert_eq!(row["ok"], true, "{name}: {row}");
        assert_eq!(row["unsupported_shadings"], 0, "unsupported shadings on {name}: {row}");
        assert_eq!(row["unsupported_patterns"], 0, "unsupported patterns on {name}: {row}");
        if row["model"].as_bool().unwrap() {
            assert!(
                row["scale_ratio"].as_f64().is_some(),
                "expected auto-calibrated scale on model drawing {name}: {row}"
            );
            assert_eq!(row["insertion_units"], 4, "expected mm insunits on {name}: {row}");
        }
        if name == "title_block-iso" {
            let src_a = row["src_area_m2"].as_f64().expect("src area");
            let rt_a = row["rt_area_m2"].as_f64().expect("rt area");
            let pct = ((rt_a / src_a) - 1.0).abs() * 100.0;
            assert!(pct < 5.0, "title_block-iso area drift {pct:.2}% (src={src_a}, rt={rt_a})");
        }
        if name == "canteen" {
            let mut originals = row["original_labels"].as_array().unwrap().clone();
            let restored = row["restored_labels"].as_array().unwrap();
            assert_eq!(originals.len(), 28);
            assert_eq!(row["dims_rec"], restored.len());
            assert!(restored.len() >= 26, "canteen dims: {row}");
            for label in restored {
                let pos = originals.iter().position(|v| v == label)
                    .unwrap_or_else(|| panic!("unexpected or duplicated dimension {label}"));
                originals.swap_remove(pos);
            }
            assert!(row["inserts_rec"].as_u64().unwrap_or(0) >= 500, "canteen inserts: {row}");
        }
        if name == "apartment" {
            assert_eq!(row["dims_rec"], 6, "apartment dims: {row}");
            assert_eq!(row["inserts_rec"], 13, "apartment inserts: {row}");
        }
    }
}

#[test]
fn blind_valve_attrib_blocks_and_dimensions_recover_via_pdf_roundtrip() {
    let td = tempfile::tempdir().expect("tempdir");
    let _ = eval_js(
        td.path(),
        r#"
        const d = new cad.Drawing({ units: "mm", font_file: "simplex.shx" });
        // Room rectangle: 3600 x 4800 mm = 17.28 m^2
        d.layer("AREA", { color: 3 });
        d.polyline([[0, 0], [3600, 0], [3600, 4800], [0, 4800]], { closed: true, layer: "AREA" });

        // Exploded horizontal dimension "3600"
        d.line(0, -100, 0, -720);
        d.line(3600, -100, 3600, -720);
        d.hatch([[0, -600], [220, -560], [220, -640]], { pattern: "SOLID" });
        d.hatch([[3600, -600], [3380, -560], [3380, -640]], { pattern: "SOLID" });
        d.line(220, -600, 3380, -600);
        d.text(1450, -500, "3600", { height: 260 });

        // Exploded vertical dimension "4800"
        d.line(-100, 0, -720, 0);
        d.line(-100, 4800, -720, 4800);
        d.hatch([[-600, 0], [-560, 220], [-640, 220]], { pattern: "SOLID" });
        d.hatch([[-600, 4800], [-560, 4580], [-640, 4580]], { pattern: "SOLID" });
        d.line(-600, 220, -600, 4580);
        d.text(-500, 2050, "4800", { height: 260, rotation: 90 });

        // 4 repeated valve symbols enclosing varying tags "V-01".."V-04"
        const valves = [
            { x: 900, y: 1200, rot: 0, tag: "V-01" },
            { x: 2700, y: 1200, rot: 90, tag: "V-02" },
            { x: 900, y: 3600, rot: 180, tag: "V-03" },
            { x: 2700, y: 3600, rot: 0, tag: "V-04" },
        ];
        for (const v of valves) {
            const r = 420;
            d.circle(v.x, v.y, r);
            const a = (v.rot * Math.PI) / 180;
            const c = Math.cos(a), s = Math.sin(a);
            d.line(v.x - r * c, v.y - r * s, v.x - 0.65 * r * c, v.y - 0.65 * r * s);
            d.line(v.x + r * c, v.y + r * s, v.x + 0.65 * r * c, v.y + 0.65 * r * s);
            d.text(v.x - 210, v.y - 75, v.tag, { height: 150 });
        }

        // Negative trap: 20 parallel vertical hatch ticks must NOT become text
        for (let i = 0; i < 20; i++) {
            const x = 1400 + i * 50;
            d.line(x, 2200, x, 2500);
        }

        d.save("blind_shx.dwg");
        return {};
        "#,
    );
    let pdf = td.path().join("blind_shx.pdf");
    render_pdf_cli(&td.path().join("blind_shx.dwg"), &pdf);
    strip_pdf_vp_key(&pdf);

    let res = eval_js(
        td.path(),
        r#"
        const imp = cad.importPdf("blind_shx.pdf", "blind_shx_rec.dwg", { mode: "recover" });
        const area = cad.measure("blind_shx_rec.dwg", { layer: "AREA", loops: true });
        const dec = cad.open("blind_shx_rec.dwg").decompile();
        const raw = cad.query("blind_shx_rec.dwg", { type: "TEXT" });
        return { imp, area_m2: area.total_net_area_m2, dec, raw };
        "#,
    )["result"]
        .clone();

    let rep = &res["imp"]["recover_report"];
    assert_eq!(
        res["imp"]["scale_source"], "dimension_consensus",
        "expected dimension consensus scale: imp={}",
        res["imp"]
    );
    assert_eq!(res["imp"]["insertion_units"], 4);
    assert_eq!(rep["dimensions_recovered"], 2, "rep={rep}");
    assert_eq!(rep["blocks_recovered"], 1, "rep={rep}");
    assert_eq!(rep["inserts_recovered"], 4, "rep={rep}");
    assert_eq!(rep["block_attributes_recovered"], 4, "rep={rep}");
    let area_m2 = res["area_m2"].as_f64().expect("measured room area");
    assert!((area_m2 - 17.28).abs() < 0.05, "expected ~17.28 m^2, got {area_m2}");
    let dec_str = res["dec"].to_string();
    for tag in ["V-01", "V-02", "V-03", "V-04"] {
        assert!(dec_str.contains(tag), "missing recovered ATTRIB {tag} in reopened DWG: {dec_str}");
    }
    let all_texts: Vec<&str> = res["raw"]["entities"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|e| e["text"].as_str())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    assert!(
        !all_texts.iter().any(|t| t.contains("1111") || t.contains("IIII")),
        "parallel hatch ticks misclassified as text: {all_texts:?}"
    );
}
