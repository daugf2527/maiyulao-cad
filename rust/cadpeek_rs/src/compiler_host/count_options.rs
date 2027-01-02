//! Counts and page bounds (`offset`, `limit`, `max_files`) that eval hands to the native host.
//!
//! `__countOptions` in `cad_stdlib.js` and this module accept the same values and fail with
//! the same `COACH_INVALID_OPTIONS` error, field for field. The native side is the boundary:
//! a `DrawingDoc` handle method (`doc._h.query(...)`) reaches it without the JS wrapper, and
//! a count it lets through can no longer be told apart from the default.
//!
//! What crosses the VM's JSON host bridge decides what this module can see. An integral JS
//! number arrives as a JSON integer up to `u64::MAX`, so `Number.MAX_SAFE_INTEGER + 1` comes
//! in as an exact-looking `u64`; every other finite number arrives as a float. `NaN` and the
//! infinities never arrive: the bridge refuses to write them as JSON, which is why the JS
//! wrapper checks them before the call.
use crate::scene_ir::PageCursor;
use serde_json::{json, Map, Value};

/// Largest integer every JSON implementation reads exactly (RFC 7493 §2.2,
/// `Number.MAX_SAFE_INTEGER`). Past it a JS number no longer names one integer.
pub(super) const MAX_EXACT_JSON_INTEGER: u64 = (1u64 << f64::MANTISSA_DIGITS) - 1;

/// A count option that is not an integer in `0..=MAX_EXACT_JSON_INTEGER`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InvalidCount {
    pub(super) option: &'static str,
    /// The largest value the option takes: `MAX_EXACT_JSON_INTEGER` for a count, less for an
    /// option whose consumer is narrower (`u32::MAX` for a pixel size).
    pub(super) max: u64,
    /// The JS `typeof` of a value that is not a number, or the number as JS `String()`
    /// writes it, the text the wrapper reports. The bridge hands over a script's number as a
    /// JSON integer or float of the same value, so its `f64` is that number exactly; JSON
    /// text is not used, since it spells numbers its own way (`1e+20`, `1e20`) and changes
    /// with the `serde_json` release.
    pub(super) actual: String,
}

impl InvalidCount {
    fn new(option: &'static str, value: &Value) -> Self {
        let actual = match value {
            Value::Number(n) => n
                .as_f64()
                .map_or_else(|| n.to_string(), cad_vm::js_number_to_string),
            Value::String(_) => "string".to_owned(),
            Value::Bool(_) => "boolean".to_owned(),
            Value::Null | Value::Array(_) | Value::Object(_) => "object".to_owned(),
        };
        Self { option, actual, max: MAX_EXACT_JSON_INTEGER }
    }

    /// The same refusal for an option that takes integers up to `max` only.
    fn up_to(self, max: u64) -> Self {
        Self { max, ..self }
    }

    pub(super) fn message(&self) -> String {
        if self.max == MAX_EXACT_JSON_INTEGER {
            format!("InvalidArgs: {} must be a nonnegative integer", self.option)
        } else {
            format!("InvalidArgs: {} must be an integer from 0 to {}", self.option, self.max)
        }
    }

    pub(super) fn how_to_fix(&self) -> String {
        let max = if self.max == MAX_EXACT_JSON_INTEGER {
            "Number.MAX_SAFE_INTEGER".to_owned()
        } else {
            self.max.to_string()
        };
        format!("Pass an integer from 0 to {max} for {}, or null or nothing for the default.", self.option)
    }
}

/// The host error the VM raises as a `CoachError`, the same object `__countOptions` throws.
impl From<InvalidCount> for String {
    fn from(err: InvalidCount) -> Self {
        json!({
            "code": "COACH_INVALID_OPTIONS",
            "name": "CoachError",
            "message": err.message(),
            "detail": {
                "option": err.option,
                "actual": err.actual,
                "how_to_fix": err.how_to_fix(),
            },
        })
        .to_string()
    }
}

/// Exact nonnegative integer from 0 to `MAX_EXACT_JSON_INTEGER`; absent or `null` gives `None`.
/// JSON does not tell `2` from `2.0` (RFC 8259 §6), so an integral float in that range counts.
fn exact_json_count(
    opts: Option<&Map<String, Value>>,
    key: &'static str,
) -> Result<Option<u64>, InvalidCount> {
    let Some(value) = opts.and_then(|o| o.get(key)).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let exact = value
        .as_u64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n <= MAX_EXACT_JSON_INTEGER as f64)
                .map(|n| n as u64)
        })
        .filter(|n| *n <= MAX_EXACT_JSON_INTEGER);
    exact
        .map(Some)
        .ok_or_else(|| InvalidCount::new(key, value))
}

/// A count or page bound: absent or `null` means the default; otherwise an integer from 0
/// to `MAX_EXACT_JSON_INTEGER`. A count past `usize::MAX` saturates: no window or file list
/// can be that long.
pub(super) fn count_option(
    opts: Option<&Map<String, Value>>,
    key: &'static str,
) -> Result<Option<usize>, InvalidCount> {
    Ok(exact_json_count(opts, key)?.map(|n| usize::try_from(n).unwrap_or(usize::MAX)))
}

/// A pixel size such as `max_px`: absent or `null` means the default; otherwise an integer
/// from 0 to `u32::MAX`, the type the renderer takes. Checked directly from `u64` (never via a
/// saturating `usize`) so 32-bit/WASM targets refuse values past `u32::MAX` too (#1736).
/// This only guards the type: the raster renderer still clamps the long edge to 8..=4096
/// (`render.rs`, same range as the CLI's `--max-px`), so whether scripts should refuse values
/// outside it instead is left to a follow-up issue rather than diverging from the CLI here.
pub(super) fn pixel_option(
    opts: Option<&Map<String, Value>>,
    key: &'static str,
) -> Result<Option<u32>, InvalidCount> {
    let max = u64::from(u32::MAX);
    let Some(n) = exact_json_count(opts, key).map_err(|e| e.up_to(max))? else {
        return Ok(None);
    };
    u32::try_from(n).map(Some).map_err(|_| {
        let value = opts.and_then(|o| o.get(key)).unwrap_or(&Value::Null);
        InvalidCount::new(key, value).up_to(max)
    })
}

/// The `offset` and `limit` window, both checked before either is used.
pub(super) fn page_cursor(
    opts: Option<&Map<String, Value>>,
    default_limit: usize,
) -> Result<PageCursor, InvalidCount> {
    Ok(PageCursor::new(
        count_option(opts, "offset")?.unwrap_or(0),
        count_option(opts, "limit")?.unwrap_or(default_limit),
    ))
}

/// A script option whose JSON value does not match the expected type (`boolean`, `string`,
/// `finite number`, or `options object`). Serializes to the same `COACH_INVALID_OPTIONS`
/// `CoachError` shape as [`InvalidCount`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InvalidOption {
    pub(super) option: &'static str,
    pub(super) expected: &'static str,
    pub(super) actual: String,
}

impl InvalidOption {
    fn new(option: &'static str, expected: &'static str, value: &Value) -> Self {
        let actual = match value {
            Value::Number(n) => n
                .as_f64()
                .map_or_else(|| n.to_string(), cad_vm::js_number_to_string),
            Value::String(_) => "string".to_owned(),
            Value::Bool(_) => "boolean".to_owned(),
            Value::Null | Value::Array(_) | Value::Object(_) => "object".to_owned(),
        };
        Self {
            option,
            expected,
            actual,
        }
    }

    pub(super) fn message(&self) -> String {
        format!("InvalidArgs: {} must be {}", self.option, self.expected)
    }

    pub(super) fn how_to_fix(&self) -> String {
        format!(
            "Pass {} for {}, or null or nothing for the default.",
            self.expected, self.option
        )
    }
}

impl From<InvalidOption> for String {
    fn from(err: InvalidOption) -> Self {
        json!({
            "code": "COACH_INVALID_OPTIONS",
            "name": "CoachError",
            "message": err.message(),
            "detail": {
                "option": err.option,
                "actual": err.actual,
                "how_to_fix": err.how_to_fix(),
            },
        })
        .to_string()
    }
}

/// Optional options object argument: absent or `null` gives `None`; non-objects fail.
pub(super) fn options_object<'a>(
    raw: Option<&'a Value>,
    option: &'static str,
) -> Result<Option<&'a Map<String, Value>>, InvalidOption> {
    match raw {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(other) => Err(InvalidOption::new(option, "an options object", other)),
    }
}

/// Optional boolean flag keeping explicit `false` distinct from absent/`null` (for alias precedence).
pub(super) fn opt_bool_option(
    opts: Option<&Map<String, Value>>,
    key: &'static str,
) -> Result<Option<bool>, InvalidOption> {
    match opts.and_then(|o| o.get(key)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(other) => Err(InvalidOption::new(key, "a boolean", other)),
    }
}

/// Optional boolean flag: absent or `null` gives `false`; non-booleans fail.
pub(super) fn bool_option(
    opts: Option<&Map<String, Value>>,
    key: &'static str,
) -> Result<bool, InvalidOption> {
    Ok(opt_bool_option(opts, key)?.unwrap_or(false))
}

/// Optional string option: absent or `null` gives `None`; non-strings fail.
pub(super) fn str_option<'a>(
    opts: Option<&'a Map<String, Value>>,
    key: &'static str,
) -> Result<Option<&'a str>, InvalidOption> {
    match opts.and_then(|o| o.get(key)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(other) => Err(InvalidOption::new(key, "a string", other)),
    }
}

/// Optional finite number option: absent or `null` gives `None`; non-numbers or non-finite fail.
pub(super) fn finite_f64_option(
    opts: Option<&Map<String, Value>>,
    key: &'static str,
) -> Result<Option<f64>, InvalidOption> {
    match opts.and_then(|o| o.get(key)) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_f64()
            .filter(|v| v.is_finite())
            .map(Some)
            .ok_or_else(|| InvalidOption::new(key, "a finite number", &Value::Number(n.clone()))),
        Some(other) => Err(InvalidOption::new(key, "a finite number", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::doc_handle::DEFAULT_DOC_LIMIT;
    use super::super::{
        call_audit_in_process, call_inspect_in_process, call_measure_in_process,
        call_query_in_process,
    };
    use super::*;
    use crate::command_dispatch::DEFAULT_QUERY_LIMIT;

    /// `-Number.MIN_VALUE`: the negative number closest to zero.
    fn neg_min_value() -> f64 {
        -f64::from_bits(1)
    }

    /// Every invalid count the review names that can cross the JSON host bridge, shaped as the
    /// bridge delivers it, with the `detail.actual` the error must report: JS `String(value)`
    /// for a number (checked against Node), `typeof value` otherwise. `NaN` and the infinities
    /// cannot cross; `compiler_host_query_flags` shows the bridge refusing them.
    fn invalid_counts() -> Vec<(Value, &'static str)> {
        vec![
            (json!(-1), "-1"),
            (json!(1.5), "1.5"),
            (json!("2"), "string"),
            (json!(false), "boolean"),
            (json!([]), "object"),
            (json!({}), "object"),
            // Number.MAX_SAFE_INTEGER + 1: the bridge writes it as an exact u64.
            (json!(MAX_EXACT_JSON_INTEGER + 1), "9007199254740992"),
            // Below 1e21 JS writes every digit; JSON libraries write `1e20` or `1e+20`.
            (json!(1e20), "100000000000000000000"),
            (json!(f64::MAX), "1.7976931348623157e+308"),
            (json!(neg_min_value()), "-5e-324"),
        ]
    }

    fn assert_coach_error(err: String, call: &str, key: &str, bad: &Value, actual: &str) {
        let body: Value = serde_json::from_str(&err)
            .unwrap_or_else(|_| panic!("{call} with {key}={bad} gave an unstructured error: {err}"));
        let how_to_fix = format!(
            "Pass an integer from 0 to Number.MAX_SAFE_INTEGER for {key}, or null or nothing for the default."
        );
        assert_eq!(
            body,
            json!({
                "code": "COACH_INVALID_OPTIONS",
                "name": "CoachError",
                "message": format!("InvalidArgs: {key} must be a nonnegative integer"),
                "detail": {"option": key, "actual": actual, "how_to_fix": how_to_fix},
            }),
            "{call} with {key}={bad}"
        );
    }

    fn rejects(got: Result<Value, String>, call: &str, key: &str, bad: &Value, actual: &str) {
        let err = got.expect_err(&format!("{call} accepted {key}={bad}"));
        assert_coach_error(err, call, key, bad, actual);
    }

    #[test]
    fn every_native_entry_rejects_each_invalid_count_with_the_coach_error() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.dxf"), "").unwrap();
        std::fs::write(dir.path().join("b.dxf"), "").unwrap();
        let root = dir.path().to_str().unwrap();
        // Never opened: the count must be refused before any file is read.
        let drawing = dir.path().join("absent.dxf");
        let drawing = drawing.to_str().unwrap();
        for key in ["offset", "limit", "max_files"] {
            for (bad, actual) in invalid_counts() {
                let opts = json!({ (key): bad.clone() });
                let opts = opts.as_object();
                assert_coach_error(count_option(opts, key).unwrap_err().into(), "count_option", key, &bad, actual);
                if key == "max_files" {
                    // A drawing path does not use max_files, and a bad one is still refused.
                    for path in [root, drawing] {
                        rejects(call_inspect_in_process(path, opts), "inspect", key, &bad, actual);
                        rejects(call_audit_in_process(path, opts), "audit", key, &bad, actual);
                    }
                    continue;
                }
                for default_limit in [DEFAULT_QUERY_LIMIT, DEFAULT_DOC_LIMIT] {
                    let err = page_cursor(opts, default_limit).unwrap_err();
                    assert_coach_error(err.into(), "page_cursor", key, &bad, actual);
                }
                rejects(call_query_in_process(drawing, opts), "query", key, &bad, actual);
                rejects(call_measure_in_process(drawing, opts, None), "measure", key, &bad, actual);
                for (mode, flag) in [
                    ("query.all", json!({"layout": "all"})),
                    ("loops", json!({"loops": true})),
                    ("all", json!({"layout": "all", "instances": true})),
                    ("rooms", json!({"rooms": true})),
                ] {
                    let mut with_mode = flag.as_object().unwrap().clone();
                    with_mode.insert(key.into(), bad.clone());
                    let call = if mode == "query.all" {
                        call_query_in_process(drawing, Some(&with_mode))
                    } else {
                        call_measure_in_process(drawing, Some(&with_mode), None)
                    };
                    rejects(call, mode, key, &bad, actual);
                }
            }
        }
    }

    #[test]
    fn null_counts_fall_back_to_their_defaults() {
        let nulls = json!({"offset": null, "limit": null, "max_files": null});
        for key in ["offset", "limit", "max_files"] {
            assert_eq!(count_option(nulls.as_object(), key).unwrap(), None, "{key}: null");
            assert_eq!(count_option(Some(&Map::new()), key).unwrap(), None, "{key}: absent");
            assert_eq!(count_option(None, key).unwrap(), None, "{key}: no options");
        }
        for default_limit in [DEFAULT_QUERY_LIMIT, DEFAULT_DOC_LIMIT] {
            for opts in [None, nulls.as_object()] {
                let page = page_cursor(opts, default_limit).unwrap();
                assert_eq!((page.offset, page.limit), (0, default_limit));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        for name in ["a.dxf", "b.dxf", "c.dxf"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        let root = dir.path().to_str().unwrap();
        let listed = |opts: Value| {
            let out = call_inspect_in_process(root, opts.as_object()).unwrap();
            (out["files_count"].as_u64().unwrap(), out["total_found"].as_u64().unwrap())
        };
        assert_eq!(listed(json!({"max_files": null})), (3, 3));
        assert_eq!(listed(json!({})), (3, 3));
        assert_eq!(listed(json!({"max_files": 0})), (0, 3));
        assert_eq!(listed(json!({"max_files": 2.0})), (2, 3));
        assert_eq!(listed(json!({"max_files": MAX_EXACT_JSON_INTEGER})), (3, 3));
    }

    #[test]
    fn count_bounds_are_the_exact_json_integers() {
        assert_eq!(MAX_EXACT_JSON_INTEGER, 9_007_199_254_740_991, "Number.MAX_SAFE_INTEGER");
        let max = MAX_EXACT_JSON_INTEGER;
        let saturated = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
        let accepted = [
            (json!(0), 0),
            (json!(0.0), 0),
            (json!(-0.0), 0),
            (json!(7.0), 7),
            (json!(max), max),
            (json!(max as f64), max),
        ];
        for (value, want) in accepted {
            let opts = json!({ "limit": value.clone() });
            assert_eq!(count_option(opts.as_object(), "limit").unwrap(), Some(saturated(want)), "limit={value}");
        }
        // One past the exact range in either representation, and the far ends of both, each
        // with the text JS `String()` gives the number the bridge carries (checked against
        // Node). `max + 2` is no JS number: it reads as the nearest one, `2^53`.
        let rejected = [
            (json!(max + 1), "9007199254740992"),
            (json!(max + 2), "9007199254740992"),
            (json!((max + 1) as f64), "9007199254740992"),
            (json!(u64::MAX), "18446744073709552000"),
            (json!(1e20), "100000000000000000000"),
            (json!(f64::MAX), "1.7976931348623157e+308"),
            (json!(i64::MIN), "-9223372036854776000"),
            (json!(-1.0), "-1"),
            (json!(-0.5), "-0.5"),
            (json!(0.5), "0.5"),
            (json!(f64::EPSILON), "2.220446049250313e-16"),
            (json!(neg_min_value()), "-5e-324"),
            (json!(f64::from_bits(1)), "5e-324"),
        ];
        for (value, actual) in rejected {
            let opts = json!({ "offset": value.clone() });
            let err = count_option(opts.as_object(), "offset").expect_err(&format!("offset={value}"));
            assert_eq!(err.option, "offset");
            assert_eq!(err.actual, actual, "offset={value}");
        }
    }

    /// `max_px` takes a `u32`: the last value is kept and the next is refused, never wrapped to 0
    /// or 10 (#1736). Whatever is wrong with the value, the error names the `u32` bound.
    #[test]
    fn pixel_sizes_stop_at_u32_max() {
        let max = u64::from(u32::MAX);
        for (value, want) in [(json!(0), 0), (json!(64.0), 64), (json!(max), u32::MAX)] {
            let opts = json!({ "max_px": value.clone() });
            assert_eq!(pixel_option(opts.as_object(), "max_px").unwrap(), Some(want), "max_px={value}");
        }
        assert_eq!(pixel_option(json!({ "max_px": null }).as_object(), "max_px").unwrap(), None);
        assert_eq!(pixel_option(None, "max_px").unwrap(), None);
        let rejected = [
            (json!(max + 1), "4294967296"),
            (json!(max + 11), "4294967306"),
            (json!((max + 1) as f64), "4294967296"),
            (json!(MAX_EXACT_JSON_INTEGER + 1), "9007199254740992"),
            (json!(-5), "-5"),
            (json!(1.5), "1.5"),
            (json!("bad"), "string"),
            (json!(true), "boolean"),
        ];
        for (value, actual) in rejected {
            let opts = json!({ "max_px": value.clone() });
            let err = pixel_option(opts.as_object(), "max_px").expect_err(&format!("max_px={value}"));
            assert_eq!((err.option, err.actual.as_str(), err.max), ("max_px", actual, max), "max_px={value}");
            let body: Value = serde_json::from_str(&String::from(err)).unwrap();
            assert_eq!(body["code"], "COACH_INVALID_OPTIONS", "max_px={value}");
            assert_eq!(body["message"], "InvalidArgs: max_px must be an integer from 0 to 4294967295");
            assert_eq!(
                body["detail"]["how_to_fix"],
                "Pass an integer from 0 to 4294967295 for max_px, or null or nothing for the default."
            );
        }
    }

    /// `detail.actual` follows JS `Number::toString` across its notation thresholds, so the
    /// native error reads like the wrapper's for any number (expected text from Node).
    #[test]
    fn actual_is_the_text_js_string_gives_the_number() {
        let cases = [
            (json!(123.456), "123.456"),
            (json!(0.000001), "0.000001"),
            (json!(1e-7), "1e-7"),
            (json!(-1e-7), "-1e-7"),
            (json!(1e21), "1e+21"),
            (json!(1.5e21), "1.5e+21"),
            (json!(-1.5e-10), "-1.5e-10"),
        ];
        for (value, actual) in cases {
            let opts = json!({ "limit": value.clone() });
            let err = count_option(opts.as_object(), "limit").expect_err(&format!("limit={value}"));
            assert_eq!(err.actual, actual, "limit={value}");
            let body: Value = serde_json::from_str(&String::from(err)).unwrap();
            assert_eq!(body["detail"]["actual"], actual, "limit={value}");
            assert_eq!(body["detail"]["option"], "limit");
        }
    }

    fn assert_invalid_option(err: String, call: &str, key: &str, expected: &str) {
        let body: Value = serde_json::from_str(&err)
            .unwrap_or_else(|_| panic!("{call} gave non-CoachError for {key}: {err}"));
        assert_eq!(body["code"], "COACH_INVALID_OPTIONS", "{call}/{key}: {body}");
        assert_eq!(
            body["message"],
            format!("InvalidArgs: {key} must be {expected}"),
            "{call}/{key}: {body}"
        );
    }

    #[test]
    fn strict_option_types_reject_bad_values_before_reading_disk() {
        for bad in [json!("Model"), json!(123), json!(true), json!([])] {
            let err = options_object(Some(&bad), "opts").unwrap_err();
            assert_invalid_option(err.into(), "options_object", "opts", "an options object");
        }
        assert!(options_object(None, "opts").unwrap().is_none());
        assert!(options_object(Some(&Value::Null), "opts").unwrap().is_none());

        let absent = "/__cadpeek_nonexistent__/drawing.dxf";
        let out = "/__cadpeek_nonexistent__/out.png";
        for bad in [json!("true"), json!(1), json!([])] {
            let opts = json!({ "no_rotate": bad });
            assert_invalid_option(
                call_inspect_in_process(absent, opts.as_object()).unwrap_err(),
                "inspect",
                "no_rotate",
                "a boolean",
            );
            assert_invalid_option(
                call_query_in_process(absent, opts.as_object()).unwrap_err(),
                "query",
                "no_rotate",
                "a boolean",
            );
            assert_invalid_option(
                call_measure_in_process(absent, opts.as_object(), None).unwrap_err(),
                "measure",
                "no_rotate",
                "a boolean",
            );
            assert_invalid_option(
                super::super::render_call::call_render_in_process(absent, out, opts.as_object())
                    .unwrap_err(),
                "render",
                "no_rotate",
                "a boolean",
            );
        }
        for bad in [json!(123), json!(false), json!({})] {
            let opts = json!({ "layout": bad });
            assert_invalid_option(
                call_inspect_in_process(absent, opts.as_object()).unwrap_err(),
                "inspect",
                "layout",
                "a string",
            );
            assert_invalid_option(
                call_query_in_process(absent, opts.as_object()).unwrap_err(),
                "query",
                "layout",
                "a string",
            );
            assert_invalid_option(
                call_measure_in_process(absent, opts.as_object(), None).unwrap_err(),
                "measure",
                "layout",
                "a string",
            );
            assert_invalid_option(
                super::super::render_call::call_render_in_process(absent, out, opts.as_object())
                    .unwrap_err(),
                "render",
                "layout",
                "a string",
            );
        }
        for bad in [json!("0.1"), json!(true), json!([])] {
            let opts = json!({ "gap_tol": bad });
            assert_invalid_option(
                call_measure_in_process(absent, opts.as_object(), None).unwrap_err(),
                "measure",
                "gap_tol",
                "a finite number",
            );
            let opts = json!({ "scale": bad });
            assert_invalid_option(
                call_measure_in_process(absent, opts.as_object(), None).unwrap_err(),
                "measure",
                "scale",
                "a finite number",
            );
        }
        let ws = tempfile::tempdir().unwrap();
        let eval_opts = super::super::CompilerEvalOpts {
            workspace: Some(ws.path().to_path_buf()),
            ..super::super::CompilerEvalOpts::default()
        };
        for call in [
            r#"cad.importPdf("in.pdf", "out.dxf", "bad")"#,
            r#"cad.inspect("in.dxf", "bad")"#,
            r#"cad.query("in.dxf", 123)"#,
            r#"cad.measure("in.dxf", true)"#,
            r#"cad.render("in.dxf", "out.png", [])"#,
            r#"cad.inspect("in.dxf", false)"#,
            r#"cad.query("in.dxf", 0)"#,
            r#"cad.measure("in.dxf", "")"#,
            r#"cad.render("in.dxf", "out.png", false)"#,
            r#"cad.importPdf("in.pdf", "out.dxf", 0)"#,
            r#"cad.render("in.dxf", "out.png", NaN)"#,
        ] {
            let err = super::super::eval_cad_script(call, &eval_opts).unwrap_err();
            assert_eq!(err["error_code"], "COACH_INVALID_OPTIONS", "{call}: {err}");
            assert!(
                err["message"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("opts must be an options object"),
                "{call}: {err}"
            );
        }
        // `source` mode in `measure` must still validate sibling options with CoachError JSON.
        let src_err = call_measure_in_process(
            absent,
            json!({ "source": "1", "layout": 123 }).as_object(),
            None,
        )
        .unwrap_err();
        assert_invalid_option(src_err, "measure.source", "layout", "a string");
        // Verify `include_hidden: false` overrides `include_hidden_layers: true` in `query`.
        let hidden_dxf = ws.path().join("hidden.dxf");
        let mut doc = acadrust::CadDocument::new();
        let mut off_layer = acadrust::tables::Layer::new("HIDDEN_L");
        off_layer.flags.off = true;
        doc.layers.add(off_layer).unwrap();
        let mut line = acadrust::entities::Line::from_coords(0.0, 0.0, 0.0, 10.0, 0.0, 0.0);
        line.common.layer = "HIDDEN_L".to_string();
        doc.add_entity(acadrust::EntityType::Line(line)).unwrap();
        acadrust::DxfWriter::new(&doc).write_to_file(&hidden_dxf).unwrap();
        let q_hidden = call_query_in_process(
            hidden_dxf.to_str().unwrap(),
            json!({ "count_only": true, "include_hidden": false, "include_hidden_layers": true }).as_object(),
        )
        .unwrap();
        assert_eq!(q_hidden["total"], 0, "{q_hidden}");
        let q_shown = call_query_in_process(
            hidden_dxf.to_str().unwrap(),
            json!({ "count_only": true, "include_hidden_layers": true }).as_object(),
        )
        .unwrap();
        assert_eq!(q_shown["total"], 1, "{q_shown}");
        // Verify `doc.render` also rejects falsy non-object `opts`.
        let doc_err = super::super::eval_cad_script(
            r#"const d = cad.open("hidden.dxf"); d.render("out.png", false);"#,
            &eval_opts,
        )
        .unwrap_err();
        assert_eq!(doc_err["error_code"], "COACH_INVALID_OPTIONS", "{doc_err}");
    }
}
