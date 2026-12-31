#![cfg(feature = "cli")]

use serde_json::Value;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

fn inspect(path: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .arg("inspect")
        .arg(path)
        .args(["--layout", "Model", "--json"])
        .args(args)
        .output()
        .expect("run inspect");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let payload: Value = serde_json::from_slice(&output.stdout).expect("inspect JSON");
    payload["inspect"].clone()
}

#[test]
fn text_summary_cap_explains_partial_results_and_recovery() {
    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    let path = dir.path().join("dense-text.dxf");
    let mut dxf = String::from("0\nSECTION\n2\nENTITIES\n");
    for i in 0..85 {
        write!(
            dxf,
            "0\nTEXT\n8\n0\n10\n0.0\n20\n{i}.0\n40\n0.5\n1\nLABEL_{i:03}\n"
        )
        .unwrap();
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(&path, dxf).expect("synthetic text drawing");

    for (args, cap) in [(&[][..], 80), (&["--max-texts", "0"][..], 0)] {
        let summary = inspect(&path, args);
        assert_eq!(summary["texts_total"], 85);
        assert_eq!(summary["texts_truncated"], true);
        assert_eq!(summary["texts"].as_array().unwrap().len(), cap);
        let hint = summary["hint"].as_str().unwrap();
        assert!(hint.starts_with(&format!("Text summary capped at {cap} of 85 texts.")));
        let keys: Vec<_> = summary.as_object().unwrap().keys().map(String::as_str).collect();
        assert!(
            keys.iter().position(|&key| key == "hint").unwrap()
                < keys.iter().position(|&key| key == "texts").unwrap()
        );
        for recovery in ["--max-texts", "--full", "ANY_TEXT", "next_offset"] {
            assert!(hint.contains(recovery), "missing {recovery}: {hint}");
        }
    }

    let complete = inspect(&path, &["--max-texts", "85"]);
    assert_eq!(complete["texts_truncated"], false);
    assert_eq!(complete["texts"].as_array().unwrap().len(), 85);
    assert!(!complete["hint"].as_str().unwrap().contains("Text summary capped"));

    let full = inspect(&path, &["--full", "--max-texts", "0"]);
    assert_eq!(full["texts_truncated"], false);
    assert_eq!(full["texts"].as_array().unwrap().len(), 85);

    let projection = inspect(&path, &["--fields", "texts"]);
    assert_eq!(projection["texts_truncated"], true);
    assert_eq!(projection["texts_total"], 85);
    assert!(projection.get("hint").is_none());
}

#[test]
fn design_note_summary_caps_both_the_sheet_and_its_frame() {
    use acadrust::entities::MText;
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector3};

    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    let path = dir.path().join("notes.dxf");
    let mut doc = CadDocument::new();
    for i in 0..85 {
        let position = Vector3::new(f64::from(i % 10) * 500., f64::from(i / 10) * 100., 0.);
        let value = format!(r"FCU-{i:04}\PDesign airflow 680 m3/h, cooling load 3.6 kW");
        let note = MText::with_value(value, position).with_height(10.);
        doc.add_entity(EntityType::MText(Box::new(note)))
            .expect("add note");
    }
    DxfWriter::new(&doc)
        .write_to_file(&path)
        .expect("write notes");

    let full = inspect(&path, &["--full", "--max-texts", "0"]);
    let notes = full["design_notes"].as_array().unwrap();
    assert_eq!(notes.len(), 85);
    let frame = &full["frames"]["frames"][0];
    assert_eq!(frame["design_notes"].as_array().unwrap().len(), 85);
    assert_eq!(frame["design_note_indices"].as_array().unwrap().len(), 85);
    assert_eq!(frame["design_notes_total"], 85);
    assert_eq!(frame["design_note_indices_total"], 85);
    assert!(frame.get("design_notes_truncated").is_none());
    assert!(frame.get("design_note_indices_truncated").is_none());
    for (args, cap) in [
        (&[][..], 80),
        (&["--max-texts", "2"][..], 2),
        (&["--max-texts", "0"][..], 0),
    ] {
        let summary = inspect(&path, args);
        assert_eq!(summary["design_notes"].as_array().unwrap().len(), cap);
        assert_eq!(summary["design_notes_total"], 85);
        assert_eq!(summary["design_notes_truncated"], true);
        let hint = summary["hint"].as_str().unwrap();
        assert!(
            hint.contains("Raise --max-texts / max_texts or use --full / full to retrieve all design notes"),
            "{hint}"
        );
        let frame = &summary["frames"]["frames"][0];
        let len = |key: &str| frame[key].as_array().map_or(0, Vec::len);
        assert_eq!(len("design_notes"), cap);
        assert_eq!(len("design_note_indices"), cap);
        assert_eq!(frame["design_notes_total"], 85);
        assert_eq!(frame["design_notes_truncated"], true);
        assert_eq!(frame["design_note_indices_total"], 85);
        assert_eq!(frame["design_note_indices_truncated"], true);
        if cap > 0 {
            assert_eq!(frame["design_notes"], summary["design_notes"]);
            assert_eq!(frame["design_note_indices"][cap - 1], cap - 1);
        }
    }
    assert_eq!(full["design_notes_total"], 85);
    assert_eq!(full["design_notes_truncated"], false);
    for fields in [
        "design_notes",
        "design_notes,frames",
        "design_notes,summary_mode",
    ] {
        let page = inspect(&path, &["--max-texts", "2", "--fields", fields]);
        assert_eq!(page["design_notes"].as_array().unwrap(), &notes[..2]);
        assert_eq!(page["design_notes_total"], 85);
        assert_eq!(page["design_notes_truncated"], true);
    }
    let counts = inspect(
        &path,
        &["--fields", "design_notes_total,design_notes_truncated"],
    );
    assert_eq!(counts["design_notes_total"], 85);
    assert_eq!(counts["design_notes_truncated"], true);
    assert!(counts.get("design_notes").is_none());
    for fields in ["texts", "frames", "texts,summary_mode"] {
        let narrow = inspect(&path, &["--fields", fields]);
        assert!(narrow.get("design_notes_total").is_none());
        assert!(narrow.get("design_notes_truncated").is_none());
    }

    let budget = inspect(&path, &["--full", "--budget-tokens", "2000"]);
    assert_eq!(budget["design_notes_total"], 85);
    assert_eq!(budget["design_notes_truncated"], true);
    let kept = budget["design_notes"].as_array().unwrap().len();
    assert!(kept < 85);
    if let Some(indices) = budget["frames"]["frames"][0]["design_note_indices"].as_array() {
        assert!(indices.iter().all(|i| i.as_u64().unwrap() < kept as u64));
    }
    assert_frame_note_metadata(&budget["frames"]["frames"][0], kept);
}

/// A frame read on its own must reveal every cut: a list shorter than its total
/// carries the matching flag, and its indices stay inside the sheet-wide list.
fn assert_frame_note_metadata(frame: &Value, top_notes: usize) {
    let len = |key: &str| frame[key].as_array().map_or(0, Vec::len) as u64;
    let total = |key: &str| frame[key].as_u64().unwrap_or(0);
    let cut = |key: &str| frame[key].as_bool().unwrap_or(false);
    assert_eq!(
        cut("design_notes_truncated"),
        len("design_notes") < total("design_notes_total"),
        "{frame}"
    );
    assert_eq!(
        cut("design_note_indices_truncated"),
        len("design_note_indices") < total("design_note_indices_total"),
        "{frame}"
    );
    if let Some(indices) = frame["design_note_indices"].as_array() {
        assert!(indices.iter().all(|i| i.as_u64().unwrap() < top_notes as u64), "{frame}");
    }
}

/// Two side-by-side A0 sheets holding `counts[f]` design notes each. Each frame
/// extracts its own notes, while `design_note_indices` index the sheet-wide list.
fn write_two_sheets(path: &Path, counts: [u32; 2]) {
    let mut dxf = String::from("0\nSECTION\n2\nENTITIES\n");
    let sheets = [(0.0_f64, counts[0]), (5200.0, counts[1])];
    for (f, (x0, n)) in sheets.into_iter().enumerate() {
        let (x1, y1) = (x0 + 4200.0, 2970.0);
        dxf.push_str("0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n");
        for (x, y) in [(x0, 0.0), (x1, 0.0), (x1, y1), (x0, y1)] {
            write!(dxf, "10\n{x:.1}\n20\n{y:.1}\n").unwrap();
        }
        for i in 0..n {
            let x = x0 + 200.0 + f64::from(i % 8) * 450.0;
            let y = 200.0 + f64::from(i / 8) * 120.0;
            write!(
                dxf,
                "0\nMTEXT\n8\n0\n10\n{x:.1}\n20\n{y:.1}\n40\n10.0\n1\n\
                 F{f}-{i:03}\\PDesign airflow 680 m3/h, cooling load 3.6 kW\n"
            )
            .unwrap();
        }
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(path, dxf).expect("two-sheet drawing");
}

#[test]
fn each_frame_flags_its_own_design_note_cuts_on_two_sheets() {
    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    let path = dir.path().join("two-sheets.dxf");
    write_two_sheets(&path, [6, 5]);

    let full = inspect(&path, &["--full", "--max-texts", "0"]);
    assert_eq!(full["design_notes_total"], 11);
    let frames = full["frames"]["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 2);
    for (frame, (notes, first)) in frames.iter().zip([(6, 0), (5, 6)]) {
        assert_eq!(frame["design_notes_total"], notes, "{frame}");
        assert_eq!(frame["design_note_indices_total"], notes, "{frame}");
        assert_eq!(frame["design_note_indices"][0], first, "{frame}");
        assert!(frame.get("design_notes_truncated").is_none(), "{frame}");
        assert!(frame.get("design_note_indices_truncated").is_none(), "{frame}");
    }

    // Per frame: notes kept, notes cut, indices kept, indices cut. The second sheet's
    // indices start at 6, so a cap of 5 keeps all of its notes but none of its indices.
    for (cap, expected) in [
        (5, [(5, true, 5, true), (5, false, 0, true)]),
        (3, [(3, true, 3, true), (3, true, 0, true)]),
        (0, [(0, true, 0, true), (0, true, 0, true)]),
        (11, [(6, false, 6, false), (5, false, 5, false)]),
    ] {
        let max_texts = cap.to_string();
        let summary = inspect(&path, &["--max-texts", &max_texts]);
        assert_eq!(summary["design_notes_truncated"], cap < 11);
        let frames = summary["frames"]["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        for (frame, (notes, notes_cut, indices, indices_cut)) in frames.iter().zip(expected) {
            let len = |key: &str| frame[key].as_array().map_or(0, Vec::len);
            let cut = |key: &str| frame[key].as_bool().unwrap_or(false);
            assert_eq!(len("design_notes"), notes, "cap {cap}: {frame}");
            assert_eq!(len("design_note_indices"), indices, "cap {cap}: {frame}");
            assert_eq!(cut("design_notes_truncated"), notes_cut, "cap {cap}: {frame}");
            assert_eq!(cut("design_note_indices_truncated"), indices_cut, "cap {cap}: {frame}");
            assert_frame_note_metadata(frame, cap);
        }
    }

    // Requested alone, frames carry no sheet-wide note counts, so each frame says it was cut.
    let alone = inspect(&path, &["--max-texts", "3", "--fields", "frames"]);
    assert!(alone.get("design_notes_total").is_none());
    let frames = alone["frames"]["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 2);
    for (frame, notes) in frames.iter().zip([6, 5]) {
        assert_eq!(frame["design_notes"].as_array().unwrap().len(), 3, "{frame}");
        assert_eq!(frame["design_notes_total"], notes, "{frame}");
        assert_eq!(frame["design_notes_truncated"], true, "{frame}");
        assert_frame_note_metadata(frame, 0);
    }

    // A token budget trims again after the cap; every frame flag follows the second cut.
    for args in [
        &["--full", "--budget-tokens", "900"][..],
        &["--max-texts", "5", "--budget-tokens", "1"][..],
    ] {
        let trimmed = inspect(&path, args);
        let pruned = trimmed["budget_pruned"].as_array().unwrap();
        assert!(pruned.iter().any(|p| p.as_str() == Some("design_notes")), "{trimmed}");
        assert_eq!(trimmed["design_notes_truncated"], true);
        let kept = trimmed["design_notes"].as_array().map_or(0, Vec::len);
        assert!(kept < 5, "{args:?}: kept {kept}");
        let frames = trimmed["frames"]["frames"].as_array().unwrap();
        assert_eq!(frames.len(), 2);
        for (frame, notes) in frames.iter().zip([6, 5]) {
            assert_eq!(frame["design_notes_total"], notes, "{frame}");
            assert_eq!(frame["design_note_indices_total"], notes, "{frame}");
            assert_eq!(frame["design_note_indices_truncated"], true, "{frame}");
            assert_frame_note_metadata(frame, kept);
        }
    }
}

/// Detection records each frame's note totals, so an in-process caller that never
/// applies the inspect cap (PyO3, `detect_frames_rs` + `attach_frames_to_inspect_obj`)
/// reports the same per-frame counts as CLI inspect, and capping only adds the flags.
#[test]
fn detected_frames_carry_note_totals_before_any_cap() {
    use _rust_core::attach_frames_to_inspect_obj;
    use _rust_core::batch_frames::detect_frames_rs;

    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    let path = dir.path().join("two-sheets.dxf");
    write_two_sheets(&path, [6, 5]);
    let ps = path.to_str().expect("utf-8 temp path");

    let detected = detect_frames_rs(ps, "Model", true).expect("in-process frames");
    let mut obj = serde_json::Map::new();
    attach_frames_to_inspect_obj(&mut obj, &detected);
    let frames = obj["frames"]["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 2);
    for (frame, notes) in frames.iter().zip([6, 5]) {
        assert_eq!(frame["design_notes"].as_array().unwrap().len(), notes, "{frame}");
        assert_eq!(frame["design_notes_total"], notes, "{frame}");
        assert_eq!(frame["design_note_indices_total"], notes, "{frame}");
        assert!(frame.get("design_notes_truncated").is_none(), "{frame}");
        assert!(frame.get("design_note_indices_truncated").is_none(), "{frame}");
    }
    // Uncapped in-process frames match CLI `--full` frames value for value.
    let full = inspect(&path, &["--full"]);
    let round_trip: Value =
        serde_json::from_str(&obj["frames"]["frames"].to_string()).expect("parse frames");
    assert_eq!(round_trip, full["frames"]["frames"]);

    // The cap keeps detection's totals and flags each cut; capping again changes nothing.
    let mut capped = detected.clone();
    capped.limit_inspect_notes(false, 3);
    let once: Value = serde_json::from_str(&serde_json::to_string(&capped.frames).unwrap())
        .expect("parse capped frames");
    capped.limit_inspect_notes(false, 3);
    assert_eq!(serde_json::to_value(&capped.frames).unwrap(), once);
    let cli = inspect(&path, &["--max-texts", "3"]);
    let cli_frames = cli["frames"]["frames"].as_array().unwrap();
    for (i, (frame, notes)) in once.as_array().unwrap().iter().zip([6, 5]).enumerate() {
        assert_eq!(frame["design_notes"].as_array().unwrap().len(), 3, "{frame}");
        assert_eq!(frame["design_notes_total"], notes, "{frame}");
        assert_eq!(frame["design_notes_truncated"], true, "{frame}");
        assert_eq!(frame["design_note_indices_total"], notes, "{frame}");
        assert_eq!(frame["design_note_indices_truncated"], true, "{frame}");
        assert_frame_note_metadata(frame, 3);
        for key in [
            "design_notes",
            "design_notes_total",
            "design_notes_truncated",
            "design_note_indices",
            "design_note_indices_total",
            "design_note_indices_truncated",
        ] {
            assert_eq!(frame.get(key), cli_frames[i].get(key), "frame {i} {key}");
        }
    }
}

/// A frameless sheet whose only closed box is a schedule table: detection rejects the
/// table as a frame and reports none, so split-frame export builds its own smart-bbox
/// fallback frame. That frame carries the sheet's notes and must carry their totals too.
fn write_frameless_schedule_sheet(path: &Path, notes: u32) {
    let mut dxf = String::from("0\nSECTION\n2\nENTITIES\n");
    let mut line = |x0: f64, y0: f64, x1: f64, y1: f64| {
        write!(
            dxf,
            "0\nLINE\n8\n0\n10\n{x0:.1}\n20\n{y0:.1}\n11\n{x1:.1}\n21\n{y1:.1}\n"
        )
        .unwrap();
    };
    for (x0, y0, x1, y1) in [
        (0.0, 0.0, 6000.0, 0.0),
        (0.0, 0.0, 0.0, 5000.0),
        (1000.0, 6000.0, 9500.0, 6000.0),
        (9500.0, 6000.0, 9500.0, 2500.0),
        (1500.0, 1500.0, 4500.0, 4200.0),
    ] {
        line(x0, y0, x1, y1);
    }
    let (tx, ty, tw, th) = (7000.0_f64, 500.0_f64, 2000.0_f64, 500.0_f64);
    for k in 1..5 {
        let y = ty + th * f64::from(k) / 5.0;
        line(tx, y, tx + tw, y);
    }
    for k in 1..3 {
        let x = tx + tw * f64::from(k) / 3.0;
        line(x, ty, x, ty + th);
    }
    dxf.push_str("0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n");
    for (x, y) in [(tx, ty), (tx + tw, ty), (tx + tw, ty + th), (tx, ty + th)] {
        write!(dxf, "10\n{x:.1}\n20\n{y:.1}\n").unwrap();
    }
    for r in 0..5 {
        for c in 0..3 {
            let x = tx + tw * f64::from(c) / 3.0 + 20.0;
            let y = ty + th * f64::from(r) / 5.0 + 30.0;
            write!(
                dxf,
                "0\nTEXT\n8\n0\n10\n{x:.1}\n20\n{y:.1}\n40\n30.0\n1\nR{r}C{c}\n"
            )
            .unwrap();
        }
    }
    for i in 0..notes {
        let x = 500.0 + f64::from(i) * 1200.0;
        write!(
            dxf,
            "0\nMTEXT\n8\n0\n10\n{x:.1}\n20\n5500.0\n40\n60.0\n1\n\
             N{i}\\PDesign airflow 680 m3/h, cooling load 3.6 kW\n"
        )
        .unwrap();
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(path, dxf).expect("frameless schedule drawing");
}

fn split_frames(path: &Path, out: &Path) -> (Value, Value) {
    let output = Command::new(env!("CARGO_BIN_EXE_maiyulao-cad"))
        .arg("render")
        .arg(path)
        .arg("-o")
        .arg(out)
        .args(["--split-frames", "--format", "png", "--json"])
        .output()
        .expect("run split-frames");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout: Value = serde_json::from_slice(&output.stdout).expect("split-frames JSON");
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(out.join("frames.json")).expect("read frames.json"),
    )
    .expect("parse frames.json");
    (stdout, manifest)
}

#[test]
fn split_frames_fallback_frame_carries_note_totals() {
    let dir = tempfile::tempdir().expect("temporary drawing directory");
    std::fs::create_dir(dir.path().join(".git")).expect("bound rule-pack discovery");
    for notes in [4_u32, 0] {
        let path = dir.path().join(format!("schedule-{notes}.dxf"));
        write_frameless_schedule_sheet(&path, notes);

        // Detection rejects the lone schedule box and reports no frame at all, so the
        // exported frame below comes from split-frame export's own fallback.
        let full = inspect(&path, &["--full"]);
        assert_eq!(full["frames"]["frame_count"], 0, "{}", full["frames"]);
        assert_eq!(full["design_notes"].as_array().map_or(0, Vec::len), notes as usize);

        let out = dir.path().join(format!("split-{notes}"));
        let (stdout, manifest) = split_frames(&path, &out);
        // Both the JSON reply and the frames.json manifest publish the exported frame.
        let item_frame = |payload: &Value| {
            let items = payload["items"].as_array().expect("items");
            assert_eq!(items.len(), 1, "{payload}");
            items[0]["frame"].clone()
        };
        for frame in &[item_frame(&stdout), item_frame(&manifest)] {
            assert_eq!(frame["source"], "smart_bbox_fallback", "{frame}");
            let len = |key: &str| frame[key].as_array().map_or(0, Vec::len);
            assert_eq!(len("design_notes"), notes as usize, "{frame}");
            assert_eq!(len("design_note_indices"), notes as usize, "{frame}");
            if notes > 0 {
                assert_eq!(frame["design_notes_total"], notes, "{frame}");
                assert_eq!(frame["design_note_indices_total"], notes, "{frame}");
            } else {
                assert!(frame.get("design_notes_total").is_none(), "{frame}");
                assert!(frame.get("design_note_indices_total").is_none(), "{frame}");
            }
            assert!(frame.get("design_notes_truncated").is_none(), "{frame}");
            assert!(frame.get("design_note_indices_truncated").is_none(), "{frame}");
            assert_frame_note_metadata(frame, notes as usize);
        }
    }
}
