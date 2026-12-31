use acadrust::{DwgReader, DxfVersion};
use serde_json::Value;
use sha2::{Digest, Sha256};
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

fn sha256_file(path: &Path) -> String {
    use std::fmt::Write as _;
    let bytes = fs::read(path).expect("read file for sha256");
    let mut out = String::with_capacity(64);
    for b in Sha256::digest(&bytes) {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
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
fn tier1_blank_creation_ac1032_and_ac1021_complex_apartment_and_reject_legacy() {
    let td = tempfile::tempdir().expect("tempdir");
    let sample = repo_root().join("examples/apartment.json");

    for (ver_str, expected_header, expected_enum) in [
        ("AC1032", &b"AC1032"[..], DxfVersion::AC1032),
        ("AC1021", &b"AC1021"[..], DxfVersion::AC1021),
    ] {
        let out_dwg = td.path().join(format!("apartment_{ver_str}.dwg"));
        let cp = Command::new(bin())
            .args([
                "annotate",
                "--create",
                &sample.to_string_lossy(),
                "--dwg-version",
                ver_str,
                "-o",
                &out_dwg.to_string_lossy(),
                "--json",
            ])
            .output()
            .expect("run annotate --create");
        assert!(
            cp.status.success(),
            "create {ver_str} failed: {}",
            String::from_utf8_lossy(&cp.stderr)
        );
        let res: Value = serde_json::from_slice(&cp.stdout).expect("parse create json");
        assert_eq!(res["ok"], true);
        assert_eq!(res["version"], ver_str);
        assert_eq!(res["readback_verified"], true);
        assert_eq!(res["blocks_created"], 3);

        let raw = fs::read(&out_dwg).expect("read dwg bytes");
        assert_eq!(&raw[..6], expected_header, "DWG header magic mismatch");
        let doc = DwgReader::from_file(&out_dwg)
            .expect("open dwg reader")
            .read()
            .expect("decode dwg");
        assert_eq!(doc.version, expected_enum);

        // Verify area takeoff and continue-editing preserve exact Tier-1 DWG version
        let edited_name = format!("apartment_{ver_str}_edited.dwg");
        let js = format!(
            r#"
            const doc = cad.open("apartment_{ver_str}.dwg");
            const s = doc.summary();
            const m = doc.measure({{ layer: "AREA", loops: true }});
            const tx = doc.beginEdit();
            tx.circle(500, 500, 120, {{ layer: "WALL" }});
            const ed = tx.commit("{edited_name}");
            doc.close();
            return {{
                top_level: s.raw_top_level_entity_count,
                expanded: s.visible_entity_count,
                area: m.total_net_area_m2,
                ed
            }};
            "#
        );
        let check = eval_js(td.path(), &js)["result"].clone();
        assert_eq!(check["top_level"], 96);
        assert_eq!(check["expanded"], 117);
        assert!((check["area"].as_f64().unwrap() - 72.0).abs() < 1e-4);
        let edited_bytes = fs::read(td.path().join(&edited_name)).expect("read edited dwg");
        assert_eq!(&edited_bytes[..6], expected_header);
    }

    // Also test JS `new cad.Drawing({ units: "mm", version: "2018" })` & `{ version: "2007" }`
    let js_create = eval_js(
        td.path(),
        r#"
        const d18 = new cad.Drawing({ units: "mm", version: "2018" });
        d18.layer("WALL", { color: 7 });
        d18.rect(0, 0, 1000, 600, { layer: "WALL" });
        const r18 = d18.save("js_2018.dwg");

        const d07 = new cad.Drawing({ units: "mm", version: "R2007" });
        d07.layer("WALL", { color: 7 });
        d07.rect(0, 0, 1000, 600, { layer: "WALL" });
        const r07 = d07.save("js_2007.dwg");
        return { v18: r18.version, v07: r07.version };
        "#,
    )["result"]
        .clone();
    assert_eq!(js_create["v18"], "AC1032");
    assert_eq!(js_create["v07"], "AC1021");
    assert_eq!(&fs::read(td.path().join("js_2018.dwg")).unwrap()[..6], b"AC1032");
    assert_eq!(&fs::read(td.path().join("js_2007.dwg")).unwrap()[..6], b"AC1021");

    // Negative falsification: legacy Tier-3 AC1015 blank creation must fail closed
    let bad_out = td.path().join("legacy_ac1015.dwg");
    let bad = Command::new(bin())
        .args([
            "annotate",
            "--create",
            &sample.to_string_lossy(),
            "--dwg-version",
            "AC1015",
            "-o",
            &bad_out.to_string_lossy(),
            "--json",
        ])
        .output()
        .expect("run invalid version");
    assert!(!bad.status.success(), "AC1015 blank creation must fail closed");
    assert!(!bad_out.exists(), "rejected creation must leave no output");
}

#[test]
fn multi_step_undo_redo_and_cross_session_byte_exact_recovery() {
    let td = tempfile::tempdir().expect("tempdir");

    // Session 1: Create AC1032 drawing with associative hatch, test in-tx undo/redo AND persistent history
    let s1 = eval_js(
        td.path(),
        r#"
        const d = new cad.Drawing({ units: "mm", version: "AC1032" });
        d.layer("BOUND", { color: 3 });
        d.layer("FILL", { color: 2 });
        d.layer("NOTE", { color: 1 });
        const outer = d.addRect(0, 0, 2000, 1000, { layer: "BOUND" });
        d.hatch({ refs: [outer] }, { associative: true, pattern: "SOLID", layer: "FILL" });
        d.save("work.dwg");

        // 1) In-transaction staging undo/redo + branch truncation
        const doc = cad.open("work.dwg");
        const tx = doc.beginEdit();
        let emptyUndoCode = null;
        try { tx.undo(); } catch (e) { emptyUndoCode = e.code; }
        tx.line(0, 0, 100, 100, { layer: "NOTE" });
        tx.circle(500, 500, 50, { layer: "NOTE" });
        const depth2 = tx.historyDepth();
        tx.undo();
        const depthAfterUndo = tx.historyDepth();
        tx.redo();
        const depthAfterRedo = tx.historyDepth();
        tx.undo();
        // New edit after undo must clear redo stack
        tx.text(100, 100, "IN_TX_KEPT", { height: 40, layer: "NOTE" });
        const depthAfterBranch = tx.historyDepth();
        tx.commit("in_tx_result.dwg");
        doc.close();

        // 2) Persistent multi-step history journal
        const h = cad.createHistory("work.dwg");
        const st0 = h.status();
        const st1 = h.apply("move_boundary", (t, curDoc) => {
            const poly = curDoc.rawEntities({ layer: "BOUND" })[0];
            t.move(poly.handle, 300, 0);
        });
        const st2 = h.apply("add_callout", (t) => {
            t.text(200, 200, "REV_2_NOTE", { height: 50, layer: "NOTE" });
        });
        return {
            emptyUndoCode,
            depth2,
            depthAfterUndo,
            depthAfterRedo,
            depthAfterBranch,
            sha0: st0.current_sha256,
            sha1: st1.current_sha256,
            sha2: st2.current_sha256,
            cursor: st2.cursor,
            total: st2.total_revisions,
        };
        "#,
    )["result"]
        .clone();

    assert_eq!(s1["emptyUndoCode"], "COACH_NOTHING_TO_UNDO");
    assert_eq!(s1["depth2"]["undo"], 2);
    assert_eq!(s1["depthAfterUndo"]["undo"], 1);
    assert_eq!(s1["depthAfterUndo"]["redo"], 1);
    assert_eq!(s1["depthAfterRedo"]["undo"], 2);
    assert_eq!(s1["depthAfterRedo"]["redo"], 0);
    assert_eq!(s1["depthAfterBranch"]["undo"], 2);
    assert_eq!(s1["depthAfterBranch"]["redo"], 0);

    let sha0 = s1["sha0"].as_str().unwrap().to_owned();
    let sha1 = s1["sha1"].as_str().unwrap().to_owned();
    let sha2 = s1["sha2"].as_str().unwrap().to_owned();
    assert_ne!(sha0, sha1);
    assert_ne!(sha1, sha2);
    assert_eq!(sha256_file(&td.path().join("work.dwg")), sha2);

    // Session 2 (separate process!): reopen history, undo twice to exact rev0 bytes, redo, then branch
    let s2 = eval_js(
        td.path(),
        r#"
        const h = cad.openHistory("work.dwg");
        const u1 = h.undo();
        const u0 = h.undo();
        let overUndo = null;
        try { h.undo(); } catch (e) { overUndo = e.code; }
        return { u1_sha: u1.current_sha256, u0_sha: u0.current_sha256, cursor: u0.cursor, overUndo };
        "#,
    )["result"]
        .clone();
    assert_eq!(s2["u1_sha"], sha1);
    assert_eq!(s2["u0_sha"], sha0);
    assert_eq!(s2["overUndo"], "COACH_NOTHING_TO_UNDO");
    // Byte-for-byte SHA-256 identity with original rev 0 on disk!
    assert_eq!(sha256_file(&td.path().join("work.dwg")), sha0);

    let s3 = eval_js(
        td.path(),
        r#"
        const h = cad.openHistory("work.dwg");
        const r1 = h.redo();
        const branched = h.apply("branch_step", (t) => {
            t.circle(900, 500, 80, { layer: "NOTE" });
        });
        return { r1_sha: r1.current_sha256, cursor: branched.cursor, total: branched.total_revisions, canRedo: branched.can_redo };
        "#,
    )["result"]
        .clone();
    assert_eq!(s3["r1_sha"], sha1);
    assert_eq!(s3["cursor"], 2);
    assert_eq!(s3["total"], 3);
    assert_eq!(s3["canRedo"], false);

    // Negative falsification: external modification outside history journal must fail closed with COACH_HISTORY_DRIFT
    fs::copy(td.path().join("in_tx_result.dwg"), td.path().join("work.dwg"))
        .expect("simulate external tamper");
    let s4 = eval_js(
        td.path(),
        r#"
        let driftCode = null;
        try {
            cad.openHistory("work.dwg");
        } catch (e) {
            driftCode = e.code;
        }
        return { driftCode };
        "#,
    )["result"]
        .clone();
    assert_eq!(s4["driftCode"], "COACH_HISTORY_DRIFT");
}

#[test]
fn pdf_import_and_imperial_dwgs_emit_valid_template_section() {
    let td = tempfile::tempdir().expect("tempdir");
    let res = eval_js(
        td.path(),
        r#"
        const m = new cad.Drawing({ units: "mm", version: "AC1032" });
        m.rect(0, 0, 1000, 500);
        m.save("metric.dwg");
        cad.render("metric.dwg", "metric.pdf");
        const imp = cad.importPdf("metric.pdf", "from_pdf.dwg");

        const inch = new cad.Drawing({ units: "in", version: "AC1027" });
        inch.rect(0, 0, 24, 12);
        inch.save("imperial.dwg");
        return { imp };
        "#,
    )["result"]
        .clone();
    assert_eq!(res["imp"]["ok"], true);

    let pdf_dwg = td.path().join("from_pdf.dwg");
    let imp_dwg = td.path().join("imperial.dwg");
    let doc_pdf = DwgReader::from_file(&pdf_dwg).unwrap().read().unwrap();
    assert_eq!(doc_pdf.header.measurement, 1);
    let doc_imp = DwgReader::from_file(&imp_dwg).unwrap().read().unwrap();
    assert_eq!(doc_imp.header.measurement, 0);
    assert!(!doc_imp.header.template_description.is_empty());

    if let Ok(dwgread) = Command::new("dwgread").arg("--version").output() {
        if dwgread.status.success() {
            for p in [&pdf_dwg, &imp_dwg] {
                let check = Command::new("dwgread")
                    .args(["-v2", &p.to_string_lossy()])
                    .output()
                    .expect("run dwgread");
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&check.stdout),
                    String::from_utf8_lossy(&check.stderr)
                );
                assert!(
                    !combined.contains("Template section not found"),
                    "dwgread reported missing Template section on {}:\n{}",
                    p.display(),
                    combined
                );
            }
        }
    }
}
