//! MCP prompts: six workflow guides for the default `compiler` profile (`cad_eval`).
//!
//! `prompts/get` only renders text. It runs no tool, reads no file and is answered on the
//! reader thread without entering the worker queue. A step may end with one example call;
//! prompt arguments are embedded as JSON string literals inside the `cad_eval` code template
//! (or replaced directly when the whole field equals `"<name>"`), so quotes, backslashes,
//! and special characters in paths stay safely escaped. doctor is a command-line check, not
//! an MCP tool, so it only appears as a shell command.
use crate::error_classify::CadError;
use serde_json::{json, Map, Value};

/// Longest prompt argument value accepted, in bytes. A value is rendered into several example
/// calls and escaped twice, so this keeps every rendered prompt far below the reply limit.
const MAX_ARG_BYTES: usize = 4096;

/// A prompt argument. MCP passes every prompt argument as a string.
struct Arg {
    name: &'static str,
    description: &'static str,
    required: bool,
}

/// A numbered step and its optional example call: a tool name and a JSON object template in
/// which `"<name>"` stands for the prompt argument `name` (either as a whole field value or
/// as a quoted literal inside a `code` string).
struct Step {
    text: &'static str,
    call: Option<(&'static str, &'static str)>,
}

struct Prompt {
    name: &'static str,
    description: &'static str,
    args: &'static [Arg],
    steps: &'static [Step],
}

const FILE: Arg = Arg {
    name: "file",
    description: "Path of the .dwg or .dxf drawing",
    required: true,
};

const PROMPTS: [Prompt; 6] = [
    Prompt {
        name: "read-drawing",
        description: "Read one drawing: compact overview first, then targeted retrieval.",
        args: &[FILE],
        steps: &[
            Step {
                text: "Get a compact overview first.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"const doc = cad.open(\"<file>\"); return doc.summary();"}"#,
                )),
            },
            Step {
                text: "Filter exact entities or text in Rust instead of dumping the whole drawing.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"const doc = cad.open(\"<file>\"); return doc.entities({ type: \"ANY_TEXT\", limit: 200 });"}"#,
                )),
            },
            Step {
                text: "Only if you must see geometry, render a bounded region to a new image file.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"return cad.render(\"<file>\", \"preview.png\", { max_px: 1200, max_kb: 100 });"}"#,
                )),
            },
            Step {
                text: "Before trusting counts or text, read degraded_hints and hiddenLayers() in every result.",
                call: None,
            },
        ],
    },
    Prompt {
        name: "check-project",
        description: "Review a folder of drawings or a .dst sheet set and confirm each finding with evidence.",
        args: &[Arg {
            name: "path",
            description: "Path of the folder of drawings or of the .dst sheet set",
            required: true,
        }],
        steps: &[
            Step {
                text: "Audit the whole project. This call is read-only.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"return cad.audit(\"<path>\");"}"#,
                )),
            },
            Step {
                text: "For each finding, open the drawing it names via cad.open(drawing) and fetch the cited items, e.g. doc.texts({ include_hidden: true }).slice(0, 50).",
                call: None,
            },
            Step {
                text: "If an item has a source_ref, render only that item via cad.render(drawing, 'item.png', { source: sourceRef }).",
                call: None,
            },
            Step {
                text: "Report each finding with the evidence you checked, and list the findings you could not confirm.",
                call: None,
            },
        ],
    },
    Prompt {
        name: "edit-and-verify",
        description: "Make a small edit in a new copy of a drawing and verify it.",
        args: &[
            Arg {
                name: "file",
                description: "Path of the source .dwg or .dxf drawing",
                required: true,
            },
            Arg {
                name: "intent",
                description: "The change to make, in plain words",
                required: true,
            },
        ],
        steps: &[
            Step {
                text: "Find the target entities and inspect their handles and snapshot version.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"const doc = cad.open(\"<file>\", { layout: \"Model\", auto_rotate: false }); return { snapshot: doc.snapshotVersion(), inserts: doc.inserts() };"}"#,
                )),
            },
            Step {
                text: "Write the edit to a new file using beginEdit() and protect(). The source drawing is never modified.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"const doc = cad.open(\"<file>\", { layout: \"Model\", auto_rotate: false }); return doc.beginEdit().protect({ layers: [\"0\"] }).commit(\"edited.dwg\");"}"#,
                )),
            },
            Step {
                text: "Check executed in the result: true means the new file exists; false means nothing was written.",
                call: None,
            },
            Step {
                text: "Compare the source with the new file and confirm that only the intended entities changed.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"return cad.diff(\"<file>\", \"edited.dwg\");"}"#,
                )),
            },
        ],
    },
    Prompt {
        name: "measure-quantities",
        description: "Measure areas or lengths and cross-check them.",
        args: &[
            FILE,
            Arg {
                name: "layout",
                description: "Layout to measure, such as Model; leave it out to let the tools choose",
                required: false,
            },
        ],
        steps: &[
            Step {
                text: "Measure areas (the default); pass { only: 'lengths' } or { only: 'blocks' } for lengths or block counts.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"return cad.measure(\"<file>\", { layout: \"<layout>\" });"}"#,
                )),
            },
            Step {
                text: "Cross-check against the audit of the same layout.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"return cad.audit(\"<file>\", { layout: \"<layout>\" });"}"#,
                )),
            },
            Step {
                text: "Check doc.summary() layouts and doc.viewports({ layout: 'all' }) before scanning entities: pin clip_model_bbox and frozen_layers_in_vp per sheet, prune far-origin outliers, and avoid layout:'all' full-loop measure on huge multi-sheet files.",
                call: None,
            },
            Step {
                text: "Verify units, scale_source, area_m2_unavailable_reason, degraded_hints, and doc.dimensions() overrides (mismatch_delta); flag uncalibrated metrics rather than assuming missing units or heights.",
                call: None,
            },
            Step {
                text: "For HATCH fill zones, group by (layer, hatch.pattern.name, color) instead of flattening whole layers together, merge each group via cad.booleanPolygons('union', hatches, []) for net area and perimeter, intersect against zone-boundary polygons if splitting areas, and cross-check unhatched loops via doc.loops().",
                call: None,
            },
            Step {
                text: "For linear bands and point blocks, run doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, bbox }) to separate short caps, collinear duplicates, paired opposite faces (half of paired_face_len for centerlines), unpaired runs, and cross-layer overlaps, alongside doc.inserts({ bbox }) for symbol counts (excluding legend templates and warning on layer 0 explosions).",
                call: None,
            },
            Step {
                text: "Bind heights, opening exclusions, and regional standard rules from schedule/note texts (doc.texts() / inspect tables), visually spot-check via cad.render({ max_px: 1200, max_kb: 100, grid: true }), and list unverified assumptions separately.",
                call: None,
            },
        ],
    },
    Prompt {
        name: "triage-degraded",
        description: "Explain degraded results and recover where a narrower call exists.",
        args: &[FILE],
        steps: &[
            Step {
                text: "Read degraded_reasons and degraded_hints.",
                call: Some((
                    "cad_eval",
                    r#"{"code":"return cad.inspect(\"<file>\", { fields: \"degraded_reasons,degraded_hints\" });"}"#,
                )),
            },
            Step {
                text: "For each hint with a non-null suggested_call, run that equivalent call via cad_eval.",
                call: None,
            },
            Step {
                text: "For hints whose suggested_call is null, report reason_code and message; they need an environment or setup change.",
                call: None,
            },
            Step {
                text: "Report what is still degraded after the retries.",
                call: None,
            },
        ],
    },
    Prompt {
        name: "diagnose-setup",
        description: "Check that the server and its environment are ready.",
        args: &[],
        steps: &[
            Step {
                text: "List tools; the default compiler profile exposes cad_eval. Confirm the runtime and inspect the 4-module API index.",
                call: Some(("cad_eval", r#"{"code":"return { helpBytes: cad.help().length, hasDts: cad.dts().length > 0 };"}"#)),
            },
            Step {
                text: "In a terminal run maiyulao-cad doctor --json (doctor is a command-line check, not an MCP tool) and read version, runtime and cjk_font_detected.",
                call: None,
            },
            Step {
                text: "If cjk_font_detected is false, some scripts may render as boxes; report it.",
                call: None,
            },
        ],
    },
];

/// The `prompts/list` result.
pub(super) fn prompts_list() -> Value {
    let prompts: Vec<Value> = PROMPTS
        .iter()
        .map(|prompt| {
            let args: Vec<Value> = prompt
                .args
                .iter()
                .map(|arg| {
                    json!({"name": arg.name, "description": arg.description, "required": arg.required})
                })
                .collect();
            json!({"name": prompt.name, "description": prompt.description, "arguments": args})
        })
        .collect();
    json!({ "prompts": prompts })
}

/// The `prompts/get` result; `Err` carries the message of a -32602 error. Arguments the
/// prompt does not declare are ignored.
pub(super) fn prompts_get(params: Option<&Value>) -> Result<Value, CadError> {
    let name = params
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .ok_or_else(|| CadError::invalid_args("Invalid params: missing prompt 'name'"))?;
    let prompt = PROMPTS
        .iter()
        .find(|prompt| prompt.name == name)
        .ok_or_else(|| {
            CadError::invalid_args(format!(
                "Unknown prompt: {}",
                super::output::clip_echo(name)
            ))
        })?;
    let given = match params.and_then(|p| p.get("arguments")) {
        None => None,
        Some(Value::Object(given)) if given.values().all(Value::is_string) => Some(given),
        Some(_) => {
            return Err(CadError::invalid_args(
                "InvalidArgs: prompt arguments must be strings",
            ))
        }
    };
    let mut values = Vec::new();
    for arg in prompt.args {
        match given
            .and_then(|given| given.get(arg.name))
            .and_then(Value::as_str)
        {
            Some(value) if value.len() > MAX_ARG_BYTES => {
                return Err(CadError::invalid_args(format!(
                    "InvalidArgs: prompt argument '{}' exceeds {MAX_ARG_BYTES} bytes",
                    arg.name
                )));
            }
            Some(value) => values.push((arg.name, value)),
            None if arg.required => {
                return Err(CadError::invalid_args(format!(
                    "Missing required argument: {}",
                    arg.name
                )))
            }
            None => {}
        }
    }
    Ok(json!({
        "description": prompt.description,
        "messages": [{"role": "user", "content": {"type": "text", "text": render(prompt, &values)}}],
    }))
}

/// The description, a `Goal:` line when the prompt takes an intent, then one numbered line
/// per step that ends with the step's example call.
fn render(prompt: &Prompt, values: &[(&str, &str)]) -> String {
    let mut lines = vec![prompt.description.to_owned()];
    if let Some((_, intent)) = values.iter().find(|(name, _)| *name == "intent") {
        lines.push(format!("Goal: {intent}"));
    }
    for (number, step) in (1..).zip(prompt.steps) {
        lines.push(match step.call {
            Some((tool, template)) => format!(
                "{number}. {} Call {tool} with {}",
                step.text,
                fill(template, prompt.args, values)
            ),
            None => format!("{number}. {}", step.text),
        });
    }
    lines.join("\n")
}

/// Escape an argument as a quoted JS/JSON string literal (including surrounding quotes).
fn js_string_literal(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

/// Substitute `"<name>"` inside a `cad_eval` code snippet in a single left-to-right pass so
/// one substituted argument value can never be re-scanned as another placeholder. When an
/// optional argument is omitted, drop an enclosing `, { <name>: "<name>" }` object literal.
fn fill_code_string(code: &str, args: &[Arg], values: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while !rest.is_empty() {
        let matched = args.iter().find_map(|arg| {
            let quoted = format!("\"<{}>\"", arg.name);
            let opt_obj = format!(", {{ {}: {quoted} }}", arg.name);
            let given = values.iter().find(|(name, _)| *name == arg.name).map(|(_, v)| *v);
            if given.is_none() && rest.starts_with(&opt_obj) {
                return Some((opt_obj.len(), String::new()));
            }
            if rest.starts_with(&quoted) {
                let replacement = given.map_or_else(|| "undefined".to_owned(), js_string_literal);
                return Some((quoted.len(), replacement));
            }
            None
        });
        if let Some((len, replacement)) = matched {
            out.push_str(&replacement);
            rest = &rest[len..];
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

/// The example call as compact JSON: a value that is exactly `"<name>"` for a declared
/// argument becomes that argument as a JSON string (or dropped if optional and missing), and
/// quoted `"<name>"` literals inside `code` are escaped via `js_string_literal`.
fn fill(template: &str, args: &[Arg], values: &[(&str, &str)]) -> String {
    let Ok(mut call) = serde_json::from_str::<Map<String, Value>>(template) else {
        // Not reached: the unit tests parse every template as a JSON object.
        return template.to_owned();
    };
    if let Some(Value::String(code)) = call.get("code").cloned() {
        call.insert(
            "code".to_owned(),
            Value::String(fill_code_string(&code, args, values)),
        );
    }
    for arg in args {
        let placeholder = Value::String(format!("<{}>", arg.name));
        let keys: Vec<String> = call
            .iter()
            .filter(|(_, value)| **value == placeholder)
            .map(|(key, _)| key.clone())
            .collect();
        let given = values.iter().find(|(name, _)| *name == arg.name);
        for key in keys {
            match given {
                // Replacing the value of an existing key keeps its position.
                Some((_, value)) => {
                    call.insert(key, Value::String((*value).to_owned()));
                }
                // shift_remove keeps the order of the other keys; remove would not.
                None => {
                    call.shift_remove(&key);
                }
            }
        }
    }
    Value::Object(call).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The message text of a successful `prompts/get`.
    fn rendered(params: Value) -> String {
        let result =
            prompts_get(Some(&params)).unwrap_or_else(|e| panic!("prompts/get {params}: {e}"));
        result
            .pointer("/messages/0/content/text")
            .and_then(Value::as_str)
            .expect("messages[0].content.text is a string")
            .to_owned()
    }

    /// The example calls of a text, in order: the tool name and the JSON after `with`.
    fn example_calls(text: &str) -> Vec<(&str, &str)> {
        text.lines()
            .filter_map(|line| line.split_once(" Call ")?.1.split_once(" with "))
            .collect()
    }

    /// Every declared argument of the prompt set to `value`.
    fn all_arguments(prompt: &Prompt, value: &str) -> Value {
        let arguments: Map<String, Value> = prompt
            .args
            .iter()
            .map(|arg| (arg.name.to_owned(), json!(value)))
            .collect();
        json!({"name": prompt.name, "arguments": arguments})
    }

    #[test]
    fn list_has_six_prompts_in_order() {
        let list = prompts_list();
        let prompts = list
            .get("prompts")
            .and_then(Value::as_array)
            .expect("prompts is an array");
        let catalogue: Vec<(&str, Vec<(&str, bool)>)> = prompts
            .iter()
            .map(|prompt| {
                let args = prompt
                    .get("arguments")
                    .and_then(Value::as_array)
                    .expect("arguments is an array")
                    .iter()
                    .map(|arg| {
                        let name = arg.get("name").and_then(Value::as_str);
                        let required = arg.get("required").and_then(Value::as_bool);
                        (
                            name.expect("argument name"),
                            required.expect("required flag"),
                        )
                    })
                    .collect();
                (
                    prompt
                        .get("name")
                        .and_then(Value::as_str)
                        .expect("prompt name"),
                    args,
                )
            })
            .collect();
        assert_eq!(
            catalogue,
            [
                ("read-drawing", vec![("file", true)]),
                ("check-project", vec![("path", true)]),
                ("edit-and-verify", vec![("file", true), ("intent", true)]),
                (
                    "measure-quantities",
                    vec![("file", true), ("layout", false)]
                ),
                ("triage-degraded", vec![("file", true)]),
                ("diagnose-setup", vec![]),
            ]
        );
    }

    #[test]
    fn get_substitutes_arguments_as_json_strings() {
        let file = r#"a"b.dwg"#;
        let text = rendered(json!({"name": "read-drawing", "arguments": {"file": file}}));
        let calls = example_calls(&text);
        assert_eq!(calls.len(), 3, "{text}");
        let expected_js_lit = js_string_literal(file);
        for (tool, raw) in calls {
            assert_eq!(tool, "cad_eval");
            let call: Value =
                serde_json::from_str(raw).unwrap_or_else(|e| panic!("{tool}: {e}: {raw}"));
            let code = call.get("code").and_then(Value::as_str).expect("code string");
            assert!(code.contains(&expected_js_lit), "{code}");
        }

        // In every prompt, each call parses, uses cad_eval, and leaves no declared placeholder.
        for prompt in &PROMPTS {
            let text = rendered(all_arguments(prompt, file));
            for (tool, raw) in example_calls(&text) {
                assert_eq!(tool, "cad_eval");
                let call: Map<String, Value> =
                    serde_json::from_str(raw).unwrap_or_else(|e| panic!("{tool}: {e}: {raw}"));
                let code = call.get("code").and_then(Value::as_str).expect("code string");
                for arg in prompt.args {
                    let placeholder = format!("<{}>", arg.name);
                    assert!(
                        !code.contains(&placeholder),
                        "{}: {tool} keeps {placeholder}",
                        prompt.name
                    );
                }
            }
        }

        // Single-pass safety: a file path containing another argument's placeholder stays intact.
        let tricky = r#"dir\"<layout>".dwg"#;
        let text = rendered(json!({"name": "measure-quantities", "arguments": {"file": tricky}}));
        let calls = example_calls(&text);
        let first: Value = serde_json::from_str(calls[0].1).unwrap();
        let code = first["code"].as_str().unwrap();
        assert_eq!(
            code,
            format!(r#"return cad.measure({});"#, js_string_literal(tricky))
        );
    }

    #[test]
    fn optional_layout_is_dropped() {
        let without =
            rendered(json!({"name": "measure-quantities", "arguments": {"file": "a.dwg"}}));
        let with = rendered(json!({
            "name": "measure-quantities",
            "arguments": {"file": "a.dwg", "layout": "A1"}
        }));
        let tools = |text: &str| {
            example_calls(text)
                .into_iter()
                .map(|(tool, _)| tool.to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(tools(&without), ["cad_eval", "cad_eval"]);
        assert_eq!(tools(&with), ["cad_eval", "cad_eval"]);
        let without_calls: Vec<String> = example_calls(&without)
            .into_iter()
            .map(|(_, raw)| {
                serde_json::from_str::<Value>(raw).unwrap()["code"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            without_calls,
            [
                r#"return cad.measure("a.dwg");"#,
                r#"return cad.audit("a.dwg");"#,
            ]
        );
        let with_calls: Vec<String> = example_calls(&with)
            .into_iter()
            .map(|(_, raw)| {
                serde_json::from_str::<Value>(raw).unwrap()["code"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            with_calls,
            [
                r#"return cad.measure("a.dwg", { layout: "A1" });"#,
                r#"return cad.audit("a.dwg", { layout: "A1" });"#,
            ]
        );
    }

    #[test]
    fn missing_required_argument_is_error() {
        let get = |params: Value| prompts_get(Some(&params));
        let missing = |name: &str| {
            Err(CadError::invalid_args(format!(
                "Missing required argument: {name}"
            )))
        };
        assert_eq!(get(json!({"name": "read-drawing"})), missing("file"));
        assert_eq!(
            get(json!({"name": "read-drawing", "arguments": {}})),
            missing("file")
        );
        assert_eq!(
            get(json!({"name": "check-project", "arguments": {"file": "a"}})),
            missing("path")
        );
        assert_eq!(
            get(json!({"name": "edit-and-verify", "arguments": {"file": "a.dwg"}})),
            missing("intent")
        );
        // An optional argument may be left out, and diagnose-setup takes none.
        assert!(get(json!({"name": "measure-quantities", "arguments": {"file": "a.dwg"}})).is_ok());
        assert!(get(json!({"name": "diagnose-setup"})).is_ok());
    }

    #[test]
    fn unknown_prompt_is_error() {
        assert_eq!(
            prompts_get(Some(&json!({"name": "no-such-prompt"}))),
            Err(CadError::invalid_args("Unknown prompt: no-such-prompt"))
        );
        for params in [
            None,
            Some(json!({})),
            Some(json!({"name": 5})),
            Some(json!("read-drawing")),
        ] {
            assert_eq!(
                prompts_get(params.as_ref()),
                Err(CadError::invalid_args(
                    "Invalid params: missing prompt 'name'"
                )),
                "{params:?}"
            );
        }
    }

    #[test]
    fn oversized_name_and_arguments_are_bounded() {
        let name = "n".repeat(1 << 20);
        let error = prompts_get(Some(&json!({"name": name}))).unwrap_err();
        let error = error.message();
        assert!(error.starts_with("Unknown prompt: nnn"), "{error:.40}");
        assert!(error.len() < 1024, "{} bytes", error.len());
        let get = |file: String| {
            prompts_get(Some(&json!({"name": "read-drawing", "arguments": {"file": file}})))
        };
        assert_eq!(
            get("\u{1}".repeat(MAX_ARG_BYTES + 1)),
            Err(CadError::invalid_args(format!(
                "InvalidArgs: prompt argument 'file' exceeds {MAX_ARG_BYTES} bytes"
            )))
        );
        assert!(get("a".repeat(MAX_ARG_BYTES)).is_ok());
    }

    #[test]
    fn arguments_must_be_strings() {
        for arguments in [
            json!({"file": 7}),
            json!({"file": "a.dwg", "extra": null}),
            json!(["a.dwg"]),
            json!("a.dwg"),
            Value::Null,
        ] {
            assert_eq!(
                prompts_get(Some(
                    &json!({"name": "read-drawing", "arguments": arguments})
                )),
                Err(CadError::invalid_args(
                    "InvalidArgs: prompt arguments must be strings"
                )),
                "{arguments}"
            );
        }
        // String arguments the prompt does not declare are ignored.
        let plain = rendered(json!({"name": "read-drawing", "arguments": {"file": "a.dwg"}}));
        let extra = rendered(json!({
            "name": "read-drawing",
            "arguments": {"file": "a.dwg", "intent": "x", "layout": "A1"}
        }));
        assert_eq!(extra, plain);
    }

    #[test]
    fn edit_and_verify_states_the_goal() {
        let text = rendered(json!({
            "name": "edit-and-verify",
            "arguments": {"file": "a.dwg", "intent": "Move the red circle 10 units right"}
        }));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 6, "{text}");
        assert_eq!(
            lines[..3],
            [
                "Make a small edit in a new copy of a drawing and verify it.",
                "Goal: Move the red circle 10 units right",
                r#"1. Find the target entities and inspect their handles and snapshot version. Call cad_eval with {"code":"const doc = cad.open(\"a.dwg\", { layout: \"Model\", auto_rotate: false }); return { snapshot: doc.snapshotVersion(), inserts: doc.inserts() };"}"#,
            ]
        );
        for (number, line) in (2..).zip(&lines[3..]) {
            assert!(line.starts_with(&format!("{number}. ")), "{line}");
        }
    }

    #[test]
    fn call_templates_are_json_objects() {
        for prompt in &PROMPTS {
            for (tool, template) in prompt.steps.iter().filter_map(|step| step.call) {
                assert_eq!(tool, "cad_eval", "{}: {tool}", prompt.name);
                assert!(
                    serde_json::from_str::<Map<String, Value>>(template).is_ok(),
                    "{}: the {tool} template is not a JSON object",
                    prompt.name
                );
            }
        }
    }

    #[test]
    fn prompt_text_is_ascii() {
        for prompt in &PROMPTS {
            let mut texts = vec![prompt.name, prompt.description];
            texts.extend(
                prompt
                    .args
                    .iter()
                    .flat_map(|arg| [arg.name, arg.description]),
            );
            for step in prompt.steps {
                texts.push(step.text);
                texts.extend(
                    step.call
                        .into_iter()
                        .flat_map(|(tool, template)| [tool, template]),
                );
            }
            for text in texts {
                assert!(
                    !text.is_empty() && text.is_ascii(),
                    "{}: {text}",
                    prompt.name
                );
            }
        }
    }
}
