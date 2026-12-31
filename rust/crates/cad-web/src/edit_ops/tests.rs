use super::*;
use crate::edit_ops::request::OwnLook;
use serde_json::{json, Value};
use std::collections::HashSet;

fn parse_ok(body: Value) -> EditRequest {
    parse_edit(&body).unwrap()
}

fn parse_err_code(body: Value) -> String {
    parse_edit(&body).unwrap_err().code
}

#[test]
fn blames_specific_handles_and_translates_refusals() {
    let handles = vec!["1F38".into(), "A4CEE".into(), "4DCF0".into(), "43".into()];
    assert_eq!(
        blamed("InvalidArgs: operations[1]: protected reactor 210D on A4CEE", &handles),
        HashSet::from(["A4CEE".into()])
    );
    assert_eq!(
        blamed(
            "LOSSY_WRITE_REFUSED: draw order reference from 0x2DF to 0xA4CEE would be invalidated",
            &handles
        ),
        HashSet::from(["A4CEE".into()])
    );
    assert_eq!(
        blamed(
            "InvalidArgs: associative HATCH 4DCC2 requires co-transforming all 43 boundary handles [4DCC4, 4DCF0]; missing 4DCC4",
            &handles
        ),
        HashSet::from(["4DCF0".into()])
    );
    assert_eq!(blamed("entity_properties(1: first=0x43)", &handles), HashSet::from(["43".into()]));
    assert!(blamed("entity_properties(1: first=0x43), objects(14)", &handles).is_empty());

    assert_eq!(explain(WebError::unprocessable("INVALID_ARGS", "external references are unsupported")).code, "EDIT_XREF");
    assert_eq!(
        explain(WebError::unprocessable(
            "LOSSY_WRITE_REFUSED",
            "draw order reference from 0x6C3A to 0x357F would be invalidated"
        ))
        .code,
        "EDIT_NEEDS_ERASE"
    );
    assert_eq!(explain(WebError::unprocessable("LOSSY_WRITE_REFUSED", "objects(14)")).code, "EDIT_FILE");
    assert_eq!(explain(WebError::unprocessable("INVALID_ARGS", "operations[0]: locked or missing layer Walls")).code, "EDIT_LOCKED");
    assert_eq!(explain(WebError::unprocessable("INVALID_ARGS", "operations[0]: value requires TEXT")).code, "EDIT_OLD");
    assert_eq!(explain(WebError::unprocessable("INVALID_ARGS", "operations[0]: value requires TEXT or MTEXT")).code, "EDIT_KIND");
}

#[test]
fn validates_shapes_settings_cuts_and_limits() {
    let line = json!({ "handle_hex": "1F", "etype": "LINE" });
    let ok = parse_ok(json!({
        "action": { "op": "rotate", "center": [0, 0], "angle_deg": 30, "layer": "x" },
        "targets": [line]
    }));
    assert!(matches!(ok.action, EditAction::Each(_)));

    for bad_action in [
        json!({ "op": "scale", "center": [0, 0], "factor": 0 }),
        json!({ "op": "array", "rows": 9999, "cols": 9999, "spacing": [1, 1] }),
        json!({ "op": "extend", "to": "../x", "end": "end" }),
        json!({ "op": "fillet", "radius": -1, "picks": [[0, 0], [1, 1]] }),
        json!({ "op": "set" }),
        json!({ "op": "set", "color": 256 }),
        json!({ "op": "set", "lineweight": 26 }),
        json!({ "op": "set", "attributes": { "A": "x" }, "color": 1 }),
    ] {
        assert_eq!(parse_err_code(json!({ "action": bad_action, "targets": [line] })), "BAD_EDIT");
    }

    let too_many_targets = vec![line.clone(); MAX_TARGETS + 1];
    assert_eq!(
        parse_err_code(json!({ "action": { "op": "delete" }, "targets": too_many_targets })),
        "EDIT_TOO_MANY"
    );

    let add_req = parse_ok(json!({
        "action": {
            "op": "add",
            "layer": "0",
            "color": 1,
            "lineweight": 50,
            "shapes": [
                { "type": "hatch", "points": [[0, 0], [9, 0], [9, 9]], "bulges": [0, 0, 0], "holes": [], "hole_bulges": [], "pattern": "SOLID", "pattern_scale": 3 }
            ]
        }
    }));
    if let EditAction::Add(add) = add_req.action {
        assert_eq!(add.look, OwnLook { color: Some(1), linetype: None, lineweight: Some(50) });
        let ops = additions(&add);
        assert!(ops[0].get("pattern_scale").is_none());
        assert_eq!(ops.len(), 2);
        assert_eq!(ops[0]["id"], "fill0");
        assert_eq!(ops[1], json!({ "op": "draw_order", "refs": ["fill0"], "to": "back" }));
    } else {
        panic!("expected Add");
    }

    // MText validation
    let mtext_ok = parse_ok(json!({
        "action": {
            "op": "add",
            "layer": "0",
            "shapes": [{ "type": "mtext", "at": [0, 0], "value": "一\n{b} \\P", "height": 1, "width": 0 }]
        }
    }));
    assert!(matches!(mtext_ok.action, EditAction::Add(_)));
    let too_long_mtext = "x".repeat(MAX_LONG_TEXT + 1);
    for bad_mtext in [
        json!({ "type": "mtext", "at": [0, 0], "value": " \n", "height": 1, "width": 5 }),
        json!({ "type": "mtext", "at": [0, 0], "value": "a\tb", "height": 1, "width": 5 }),
        json!({ "type": "mtext", "at": [0, 0], "value": "x", "height": 1, "width": -1 }),
        json!({ "type": "mtext", "at": [0, 0], "value": too_long_mtext, "height": 1, "width": 5 }),
    ] {
        assert_eq!(
            parse_err_code(json!({ "action": { "op": "add", "layer": "0", "shapes": [bad_mtext] } })),
            "BAD_EDIT"
        );
    }
}

#[test]
fn validates_draw_order_targets_and_lowers_hatch_order_and_strict_guards() {
    let targets = vec![
        EditTarget { handle_hex: "A1".into(), etype: "TEXT".into(), block: None },
        EditTarget { handle_hex: "B2".into(), etype: "INSERT".into(), block: None },
    ];
    for fields in [
        json!({ "op": "draw_order", "to": "front", "handles": ["DEAD"] }),
        json!({ "op": "draw_order", "to": "back", "handles": ["DEAD"] }),
        json!({ "op": "draw_order", "below": ["C3", "D4"], "handles": ["DEAD"] }),
    ] {
        let req = parse_ok(json!({ "targets": targets, "action": fields }));
        let EditAction::Curve(curve) = req.action else {
            panic!("expected Curve");
        };
        let lowered = curve_operation(&curve, &targets);
        assert_eq!(lowered["op"], "draw_order");
        assert_eq!(lowered["handles"], json!(["A1", "B2"]));
    }

    for bad_fields in [
        json!({ "op": "draw_order" }),
        json!({ "op": "draw_order", "to": "above" }),
        json!({ "op": "draw_order", "below": [] }),
        json!({ "op": "draw_order", "below": ["C3"], "to": "back" }),
        json!({ "op": "draw_order", "below": ["a1"] }),
        json!({ "op": "draw_order", "below": ["0B2"] }),
        json!({ "op": "draw_order", "below": ["C", "c"] }),
        json!({ "op": "draw_order", "below": ["foo"] }),
    ] {
        assert_eq!(parse_err_code(json!({ "targets": targets, "action": bad_fields })), "BAD_EDIT");
    }
    let many_refs: Vec<String> = (1..=MAX_TARGETS + 1)
        .map(|i| format!("{:X}", 0x1000 + i))
        .collect();
    assert_eq!(
        parse_err_code(json!({
            "targets": targets,
            "action": { "op": "draw_order", "below": many_refs }
        })),
        "EDIT_TOO_MANY"
    );
    assert_eq!(
        parse_err_code(json!({
            "targets": [targets[0].clone(), targets[0].clone()],
            "action": { "op": "draw_order", "to": "front" }
        })),
        "BAD_EDIT"
    );

    // Multi-hatch additions share one trailing draw_order back step
    let fill = json!({
        "type": "hatch",
        "points": [[0, 0], [9, 0], [9, 9]],
        "bulges": [0, 0, 0],
        "holes": [],
        "hole_bulges": [],
        "pattern": "SOLID"
    });
    let two_fills = parse_ok(json!({
        "action": { "op": "add", "layer": "0", "shapes": [fill.clone(), fill] }
    }));
    let EditAction::Add(add) = two_fills.action else {
        panic!("expected Add");
    };
    let ops = additions(&add);
    assert_eq!(ops.len(), 3);
    assert_eq!(ops[0]["id"], "fill0");
    assert_eq!(ops[1]["id"], "fill1");
    assert_eq!(ops[2], json!({ "op": "draw_order", "refs": ["fill0", "fill1"], "to": "back" }));

    // Strict degraded check and unchanged draw_order check
    let degraded_err = reject_if_degraded(json!({ "degraded": true })).unwrap_err();
    assert_eq!(degraded_err.code, "LOSSY_WRITE_REFUSED");
    assert_eq!(explain(degraded_err).code, "EDIT_FILE");
    assert!(is_unchanged_draw_order(&json!({ "changes": [{ "op": "draw_order", "changed": false }] })));
    assert!(!is_unchanged_draw_order(&json!({ "changes": [{ "op": "add" }, { "op": "draw_order", "changed": false }] })));
}

#[test]
fn lowers_placed_rotate_array_and_polar_operations() {
    let target = EditTarget { handle_hex: "A".into(), etype: "LINE".into(), block: None };
    let text = EditTarget { handle_hex: "B".into(), etype: "TEXT".into(), block: None };
    let rot_copy = each_operation(
        &request::EachAction::Rotate { center: [0.0, 0.0], angle_deg: 90.0, copy_at: Some([10.0, 0.0]) },
        std::slice::from_ref(&target),
    );
    assert_eq!(rot_copy.len(), 2);
    assert_eq!(rot_copy[0].operation["op"], "copy");
    assert_eq!(rot_copy[1].operation["ref"], "copy0");

    let arr_ops = each_operation(
        &request::EachAction::Array { rows: 2, cols: 2, spacing: [10.0, 5.0] },
        &[text],
    );
    assert_eq!(arr_ops.len(), 3);
    assert_eq!(arr_ops[0].operation["handle_hex"], "B");
    assert_eq!(arr_ops[1].operation["ref"], "copy0.0");

    let polar_ops = each_operation(
        &request::EachAction::Polar { center: [1.0, 1.0], items: 3, step_deg: 90.0 },
        &[target],
    );
    assert_eq!(polar_ops.len(), 4);
}

#[test]
fn refuses_too_many_operations_at_the_same_limit_as_the_full_list() {
    let targets = |count: usize, etype: &str| -> Vec<EditTarget> {
        (1..=count)
            .map(|i| EditTarget {
                handle_hex: format!("{i:X}"),
                etype: etype.into(),
                block: None,
            })
            .collect()
    };
    let grid = |rows, cols| request::EachAction::Array { rows, cols, spacing: [1.0, 1.0] };
    let ring = |items| request::EachAction::Polar { center: [0.0, 0.0], items, step_deg: 1.0 };
    for (action, count) in [
        (grid(1, 1025), 1),
        (grid(1, 1026), 1),
        (grid(3, 3), 128),
        (grid(3, 3), 129),
        (ring(513), 1),
        (ring(514), 1),
    ] {
        let texts = targets(count, "TEXT");
        assert_eq!(
            needs_more_than(MAX_TARGETS, &action, &texts),
            each_operation(&action, &texts).len() > MAX_TARGETS
        );
    }
    assert!(!needs_more_than(MAX_TARGETS, &grid(100, 100), &targets(MAX_TARGETS, "LINE")));
    assert!(needs_more_than(MAX_TARGETS, &grid(100, 100), &targets(MAX_TARGETS, "TEXT")));
    assert!(needs_more_than(MAX_TARGETS, &ring(10_000), &targets(MAX_TARGETS, "TEXT")));
}

#[test]
fn leave_out_filters_protected_and_keeps_linked_partners() {
    let targets: Vec<EditTarget> = (0..20)
        .map(|i| EditTarget { handle_hex: format!("H{i}"), etype: "LINE".into(), block: None })
        .collect();
    let locked: HashSet<&str> = ["H1", "H9", "H10", "H18"].into_iter().collect();

    let result = leave_out(targets.clone(), |list, _| {
        let has = |name: &str| list.iter().any(|t| t.handle_hex == name);
        if let Some(bad) = list.iter().find(|t| locked.contains(t.handle_hex.as_str())) {
            return Ok(Refusal {
                handles: HashSet::from([bad.handle_hex.clone()]),
                linked: false,
            });
        }
        if has("H0") != has("H19") {
            let lonely = if has("H0") { "H0" } else { "H19" };
            return Ok(Refusal {
                handles: HashSet::from([lonely.to_string()]),
                linked: true,
            });
        }
        Ok(Refusal::default())
    })
    .unwrap();

    let kept: HashSet<String> = result.into_iter().map(|t| t.handle_hex).collect();
    assert_eq!(kept.len(), 16);
    assert!(kept.contains("H0"));
    assert!(kept.contains("H19"));
    assert!(!kept.contains("H1"));
}
