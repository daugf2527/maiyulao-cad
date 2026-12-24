#![cfg(feature = "cli")]
//! set 操作的字段级 expected_old 与 impact.details 文字事实 —— CLI 黑盒测试
//! - expected_old 只能声明本次 set 实际修改的字段（value / text_override / attributes），
//!   在任何修改之前与“本批次执行到该操作时”的实体当前值比较；不匹配时整批拒绝，
//!   错误串为 `InvalidArgs: operations[i]: expected_old mismatch: ...`，不创建输出文件、
//!   不残留 `.cad-review-` 暂存文件。
//! - attributes 的 tag 大写归一；DIMENSION 无 override 时以 "" 或 "<>" 声明（二者等价）；
//!   TEXT value 接受存储值或 query 返回的解码文字。
//! - impact.details 的 before/after 含 TEXT text、INSERT attributes、DIMENSION text_override。
//! 夹具由 `annotate --create` 在临时目录内合成（TEXT、线性 DIMENSION、带 NUMBER 属性的 INSERT），
//! DXF 与 DWG 各一份。断言不依赖宿主路径，失败消息中的 stderr 以 <tmp> 占位临时目录。
use serde_json::{json, Value};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// CLI 调用的存活性上限（存活性检查，非性能断言）：单次 create / edit 在 debug 构建下远低于 1 s
const LIVENESS: Duration = Duration::from_secs(60);

/// 轮询子进程退出的间隔
const POLL: Duration = Duration::from_millis(20);

/// 失败消息中引用的 stderr 尾部字节数
const STDERR_TAIL_BYTES: usize = 2000;

/// 读取 stderr 捕获文件的末尾约 STDERR_TAIL_BYTES 字节，临时目录绝对路径替换为 <tmp>
fn stderr_tail(path: &Path, tmp: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(STDERR_TAIL_BYTES);
    let text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
        .replace(path_str(tmp), "<tmp>")
}

/// 有界运行 CLI：stdout / stderr 重定向到临时目录根部的文件，每 POLL 轮询 try_wait；
/// 超过 LIVENESS 先 kill + wait 回收再 panic。返回 (退出状态, stdout 文本, stderr 尾部)
fn run_cli(tmp: &Path, tag: &str, args: &[&str]) -> (ExitStatus, String, String) {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut child = hermetic_cmd()
        .args(args)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"))
        .spawn()
        .expect("spawn maiyulao-cad");
    let deadline = Instant::now() + LIVENESS;
    let exit = loop {
        if let Some(exit) = child.try_wait().expect("poll maiyulao-cad") {
            break exit;
        }
        if Instant::now() > deadline {
            child.kill().expect("kill non-terminating maiyulao-cad");
            child.wait().expect("reap killed maiyulao-cad");
            panic!(
                "{tag}: CLI did not terminate within {LIVENESS:?} (存活性检查，非性能断言); stderr tail: {}",
                stderr_tail(&err_path, tmp)
            );
        }
        std::thread::sleep(POLL);
    };
    let stdout = std::fs::read_to_string(&out_path).expect("read stdout capture");
    (exit, stdout, stderr_tail(&err_path, tmp))
}

/// run_cli 并断言成功退出，返回解析后的 JSON
fn run_cli_json(tmp: &Path, tag: &str, args: &[&str]) -> Value {
    let (exit, stdout, stderr) = run_cli(tmp, tag, args);
    assert!(
        exit.success(),
        "{tag}: CLI exited with {:?}; stderr tail: {stderr}",
        exit.code()
    );
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{tag}: CLI stdout is not JSON: {e}; stderr tail: {stderr}"))
}

/// run_cli 并断言非 0 退出，返回 stderr 尾部
fn run_cli_err(tmp: &Path, tag: &str, args: &[&str]) -> String {
    let (exit, stdout, stderr) = run_cli(tmp, tag, args);
    assert!(
        !exit.success(),
        "{tag}: CLI unexpectedly succeeded; stdout: {stdout}"
    );
    stderr
}

/// 合成图纸中三个被编辑实体的句柄
struct Fixture {
    path: PathBuf,
    snapshot: Value,
    text: String,
    dimension: String,
    insert: String,
}

/// `annotate --create` 生成 TEXT "客厅"、x 向线性尺寸与 NUMBER=D-03 的属性块 INSERT
fn create(tmp: &Path, ext: &str) -> Fixture {
    let spec = tmp.join(format!("create-{ext}.json"));
    let drawing = json!({
        "units": "mm",
        "layers": [{"name": "T", "color": 1}],
        "blocks": [{"name": "TAG", "entities": [
            {"type": "rect", "from": [0, 0], "to": [100, 50]},
            {"type": "attdef", "tag": "NUMBER", "at": [10, 10], "height": 20, "default": "N-01"}
        ]}],
        "entities": [
            {"type": "text", "layer": "T", "at": [0, 200], "value": "客厅", "height": 50},
            {"type": "dimension", "layer": "T", "from": [0, 0], "to": [1000, 0], "axis": "x", "offset": -300},
            {"type": "insert", "block": "TAG", "at": [500, 500], "attributes": {"NUMBER": "D-03"}}
        ]
    });
    std::fs::write(&spec, drawing.to_string()).expect("write create spec");
    let path = tmp.join(format!("src.{ext}"));
    let created = run_cli_json(
        tmp,
        &format!("create-{ext}"),
        &[
            "annotate",
            "--create",
            path_str(&spec),
            "-o",
            path_str(&path),
            "--json",
        ],
    );
    let entities = created["entities"].as_array().expect("entities array");
    let find = |prefix: &str| {
        entities
            .iter()
            .find(|e| e["etype"].as_str().is_some_and(|t| t.starts_with(prefix)))
            .and_then(|e| e["handle_hex"].as_str())
            .unwrap_or_else(|| panic!("created {prefix} handle in {created}"))
            .to_owned()
    };
    Fixture {
        text: find("TEXT"),
        dimension: find("DIMENSION"),
        insert: find("INSERT"),
        snapshot: created["snapshot_version"].clone(),
        path,
    }
}

/// 写入编辑请求，返回 annotate --edit 的参数
fn edit_args(
    tmp: &Path,
    tag: &str,
    src: &Path,
    snapshot: &Value,
    ops: Value,
    out: &Path,
) -> Vec<String> {
    let spec = tmp.join(format!("{tag}.edit.json"));
    let request = json!({"snapshot_version": snapshot, "operations": ops});
    std::fs::write(&spec, request.to_string()).expect("write edit spec");
    [
        "annotate",
        path_str(src),
        "--edit",
        path_str(&spec),
        "-o",
        path_str(out),
        "--json",
    ]
    .map(str::to_owned)
    .to_vec()
}

fn edit_ok(tmp: &Path, tag: &str, src: &Path, snapshot: &Value, ops: Value, out: &Path) -> Value {
    let args = edit_args(tmp, tag, src, snapshot, ops, out);
    let v = run_cli_json(
        tmp,
        tag,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert_eq!(v["published"], true, "{tag}: {v}");
    v
}

/// 编辑被拒：返回 stderr，并断言输出文件与暂存文件都不存在
fn edit_refused(
    tmp: &Path,
    tag: &str,
    src: &Path,
    snapshot: &Value,
    ops: Value,
    out: &Path,
) -> String {
    let args = edit_args(tmp, tag, src, snapshot, ops, out);
    let stderr = run_cli_err(
        tmp,
        tag,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert!(!out.exists(), "{tag}: refused edit created its output");
    let staged: Vec<_> = std::fs::read_dir(tmp)
        .expect("read tempdir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(".cad-review-"))
        .map(|e| e.file_name())
        .collect();
    assert!(
        staged.is_empty(),
        "{tag}: staging files left behind: {staged:?}"
    );
    stderr
}

/// impact.details 中某句柄的条目
fn detail<'a>(v: &'a Value, handle: &str) -> &'a Value {
    v["impact"]["details"]
        .as_array()
        .expect("impact.details array")
        .iter()
        .find(|d| d["handle_hex"] == handle)
        .unwrap_or_else(|| panic!("impact.details lacks {handle}: {v}"))
}

#[test]
fn text_value_expected_old_match_publishes() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let f = create(tmp.path(), ext);
        let out = tmp.path().join(format!("text-ok.{ext}"));
        let v = edit_ok(
            tmp.path(),
            &format!("text-ok-{ext}"),
            &f.path,
            &f.snapshot,
            json!([{"op": "set", "handle_hex": f.text, "value": "起居室", "expected_old": {"value": "客厅"}}]),
            &out,
        );
        let d = detail(&v, &f.text);
        assert_eq!(d["before"]["text"], "客厅", "{ext}: {d}");
        assert_eq!(d["after"]["text"], "起居室", "{ext}: {d}");
        assert!(out.exists());
    }
}

#[test]
fn text_value_expected_old_mismatch_refuses() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let f = create(tmp.path(), ext);
        let out = tmp.path().join(format!("text-bad.{ext}"));
        let stderr = edit_refused(
            tmp.path(),
            &format!("text-bad-{ext}"),
            &f.path,
            &f.snapshot,
            json!([{"op": "set", "handle_hex": f.text, "value": "起居室", "expected_old": {"value": "WRONG"}}]),
            &out,
        );
        assert!(
            stderr.contains(r#"InvalidArgs: operations[0]: expected_old mismatch: value expected "WRONG" got "客厅""#),
            "{ext}: {stderr}"
        );
    }
}

#[test]
fn attributes_expected_old_match_and_mismatch() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    // 小写 tag 与 INSERT 的 NUMBER 属性按大写归一匹配
    let v = edit_ok(
        tmp.path(),
        "attr-ok",
        &f.path,
        &f.snapshot,
        json!([{"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"},
                "expected_old": {"attributes": {"number": "D-03"}}}]),
        &tmp.path().join("attr-ok.dxf"),
    );
    let d = detail(&v, &f.insert);
    assert_eq!(d["before"]["attributes"], json!({"NUMBER": "D-03"}), "{d}");
    assert_eq!(d["after"]["attributes"], json!({"NUMBER": "D-13"}), "{d}");

    let stderr = edit_refused(
        tmp.path(),
        "attr-bad",
        &f.path,
        &f.snapshot,
        json!([{"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"},
                "expected_old": {"attributes": {"NUMBER": "D-99"}}}]),
        &tmp.path().join("attr-bad.dxf"),
    );
    assert!(
        stderr.contains(r#"InvalidArgs: operations[0]: expected_old mismatch: attributes[NUMBER] expected "D-99" got "D-03""#),
        "{stderr}"
    );
}

#[test]
fn text_override_expected_old_two_steps() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    // 新建尺寸没有 override：impact 读作 null，expected_old 以 "" 声明
    let first_out = tmp.path().join("override-a.dxf");
    let first = edit_ok(
        tmp.path(),
        "override-a",
        &f.path,
        &f.snapshot,
        json!([{"op": "set", "handle_hex": f.dimension, "text_override": "A",
                "expected_old": {"text_override": ""}}]),
        &first_out,
    );
    let d = detail(&first, &f.dimension);
    assert_eq!(d["before"]["text_override"], Value::Null, "{d}");
    assert_eq!(d["after"]["text_override"], "A", "{d}");

    let second_out = tmp.path().join("override-b.dxf");
    let second = edit_ok(
        tmp.path(),
        "override-b",
        &first_out,
        &first["snapshot_version"],
        json!([{"op": "set", "handle_hex": f.dimension, "text_override": "B",
                "expected_old": {"text_override": "A"}}]),
        &second_out,
    );
    assert_eq!(detail(&second, &f.dimension)["after"]["text_override"], "B");

    let stderr = edit_refused(
        tmp.path(),
        "override-z",
        &second_out,
        &second["snapshot_version"],
        json!([{"op": "set", "handle_hex": f.dimension, "text_override": "C",
                "expected_old": {"text_override": "Z"}}]),
        &tmp.path().join("override-z.dxf"),
    );
    assert!(
        stderr.contains(r#"InvalidArgs: operations[0]: expected_old mismatch: text_override expected "Z" got "B""#),
        "{stderr}"
    );
}

#[test]
fn expected_old_undeclared_field_rejected() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    let cases = [
        (
            "undeclared-value",
            json!({"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"},
                   "expected_old": {"value": "x"}}),
            "InvalidArgs: operations[0]: expected_old.value requires value",
        ),
        (
            "undeclared-tag",
            json!({"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"},
                   "expected_old": {"attributes": {"WIDTH": "900"}}}),
            "InvalidArgs: operations[0]: expected_old.attributes[WIDTH] requires attributes[WIDTH]",
        ),
        (
            "undeclared-override",
            json!({"op": "set", "handle_hex": f.text, "value": "起居室",
                   "expected_old": {"text_override": ""}}),
            "InvalidArgs: operations[0]: expected_old.text_override requires text_override",
        ),
        (
            "duplicate-tag",
            json!({"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"},
                   "expected_old": {"attributes": {"NUMBER": "D-03", "number": "D-03"}}}),
            "InvalidArgs: operations[0]: duplicate expected_old attribute tag",
        ),
        (
            "wrong-type",
            json!({"op": "set", "handle_hex": f.insert, "value": "x", "expected_old": {"value": "y"}}),
            "InvalidArgs: operations[0]: expected_old.value requires TEXT",
        ),
        (
            "empty",
            json!({"op": "set", "handle_hex": f.text, "value": "起居室", "expected_old": {}}),
            "InvalidArgs: operations[0]: empty expected_old",
        ),
        (
            "unknown-key",
            json!({"op": "set", "handle_hex": f.text, "value": "起居室", "expected_old": {"foo": 1}}),
            "InvalidArgs: operations[0]: unknown field `foo`",
        ),
        (
            "override-on-text",
            json!({"op": "set", "handle_hex": f.text, "text_override": "A",
                   "expected_old": {"text_override": ""}}),
            "InvalidArgs: operations[0]: expected_old.text_override requires DIMENSION",
        ),
        (
            "attributes-on-text",
            json!({"op": "set", "handle_hex": f.text, "attributes": {"NUMBER": "x"},
                   "expected_old": {"attributes": {"NUMBER": "y"}}}),
            "InvalidArgs: operations[0]: expected_old.attributes requires INSERT",
        ),
        (
            "missing-attribute",
            json!({"op": "set", "handle_hex": f.insert, "attributes": {"MISSING": "x"},
                   "expected_old": {"attributes": {"MISSING": "y"}}}),
            r#"InvalidArgs: operations[0]: expected_old mismatch: attributes[MISSING] expected "y" got no attribute"#,
        ),
    ];
    for (tag, op, message) in cases {
        let out = tmp.path().join(format!("{tag}.dxf"));
        let stderr = edit_refused(tmp.path(), tag, &f.path, &f.snapshot, json!([op]), &out);
        assert!(
            stderr.contains(message),
            "{tag}: expected {message:?} in {stderr}"
        );
    }
}

#[test]
fn expected_old_compares_value_at_batch_position() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    // 第二个操作的旧值是第一个操作的结果，而不是源文件值
    let v = edit_ok(
        tmp.path(),
        "chain-ok",
        &f.path,
        &f.snapshot,
        json!([
            {"op": "set", "handle_hex": f.text, "value": "起居室", "expected_old": {"value": "客厅"}},
            {"op": "set", "handle_hex": f.text, "value": "餐厅", "expected_old": {"value": "起居室"}}
        ]),
        &tmp.path().join("chain-ok.dxf"),
    );
    assert_eq!(detail(&v, &f.text)["after"]["text"], "餐厅");

    let stderr = edit_refused(
        tmp.path(),
        "chain-bad",
        &f.path,
        &f.snapshot,
        json!([
            {"op": "set", "handle_hex": f.text, "value": "起居室"},
            {"op": "set", "handle_hex": f.text, "value": "餐厅", "expected_old": {"value": "客厅"}}
        ]),
        &tmp.path().join("chain-bad.dxf"),
    );
    assert!(
        stderr.contains(r#"InvalidArgs: operations[1]: expected_old mismatch: value expected "客厅" got "起居室""#),
        "{stderr}"
    );
}

#[test]
fn impact_facts_include_text_attributes_override() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    let v = edit_ok(
        tmp.path(),
        "facts",
        &f.path,
        &f.snapshot,
        json!([
            {"op": "set", "handle_hex": f.text, "value": "起居室"},
            {"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"}},
            {"op": "set", "handle_hex": f.dimension, "text_override": "<> MM"}
        ]),
        &tmp.path().join("facts.dxf"),
    );
    let text = detail(&v, &f.text);
    assert_eq!(
        (&text["before"]["text"], &text["after"]["text"]),
        (&json!("客厅"), &json!("起居室"))
    );
    let insert = detail(&v, &f.insert);
    assert_eq!(insert["before"]["attributes"], json!({"NUMBER": "D-03"}));
    assert_eq!(insert["after"]["attributes"], json!({"NUMBER": "D-13"}));
    let dim = detail(&v, &f.dimension);
    assert!(
        dim["before"]
            .as_object()
            .expect("before")
            .contains_key("text_override"),
        "{dim}"
    );
    assert_eq!(dim["before"]["text_override"], Value::Null);
    assert_eq!(dim["after"]["text_override"], "<> MM");
}

#[test]
fn dwg_attributes_expected_old() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dwg");
    let v = edit_ok(
        tmp.path(),
        "dwg-attr-ok",
        &f.path,
        &f.snapshot,
        json!([{"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"},
                "expected_old": {"attributes": {"NUMBER": "D-03"}}}]),
        &tmp.path().join("dwg-attr-ok.dwg"),
    );
    assert_eq!(
        detail(&v, &f.insert)["after"]["attributes"],
        json!({"NUMBER": "D-13"})
    );

    let stderr = edit_refused(
        tmp.path(),
        "dwg-attr-bad",
        &f.path,
        &f.snapshot,
        json!([{"op": "set", "handle_hex": f.insert, "attributes": {"NUMBER": "D-13"},
                "expected_old": {"attributes": {"NUMBER": "D-99"}}}]),
        &tmp.path().join("dwg-attr-bad.dwg"),
    );
    assert!(
        stderr.contains(r#"InvalidArgs: operations[0]: expected_old mismatch: attributes[NUMBER] expected "D-99" got "D-03""#),
        "{stderr}"
    );
}

/// TEXT DF 存储 %%c/%%d/%%p/%%u 控制码；query 返回解码后的文字。
/// expected_old.value 接受两者之一，不符时消息同时给出存储值与解码值
#[test]
fn text_value_expected_old_accepts_query_decoded_text() {
    let tmp = hermetic_tempdir();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/torture_master.dxf");
    let copy = tmp.path().join("torture.dxf");
    std::fs::copy(&fixture, &copy).expect("copy torture_master.dxf");
    let q = run_cli_json(
        tmp.path(),
        "torture-query",
        &["query", path_str(&copy), "--layout", "Model", "--json"],
    );
    let snapshot = q["snapshot_version"].clone();
    let decoded = q["entities"]
        .as_array()
        .expect("query entities")
        .iter()
        .find(|e| e["handle_hex"] == "DF")
        .and_then(|e| e["text"].as_str())
        .unwrap_or_else(|| panic!("query text of DF in {q}"))
        .to_owned();
    assert_eq!(decoded, "设计说明: 直径Ø100 角度45° 公差±0.5 下划线基准");
    let stored = "设计说明: 直径%%c100 角度45%%d 公差%%p0.5 %%u下划线基准%%u";
    for (tag, old) in [("decoded", decoded.as_str()), ("stored", stored)] {
        edit_ok(
            tmp.path(),
            &format!("df-{tag}"),
            &copy,
            &snapshot,
            json!([{"op": "set", "handle_hex": "DF", "value": "X", "expected_old": {"value": old}}]),
            &tmp.path().join(format!("df-{tag}.dxf")),
        );
    }
    let stderr = edit_refused(
        tmp.path(),
        "df-wrong",
        &copy,
        &snapshot,
        json!([{"op": "set", "handle_hex": "DF", "value": "X", "expected_old": {"value": "WRONG"}}]),
        &tmp.path().join("df-wrong.dxf"),
    );
    let message = format!(
        "InvalidArgs: operations[0]: expected_old mismatch: value expected \"WRONG\" got {stored:?} (decoded {decoded:?})"
    );
    assert!(
        stderr.contains(&message),
        "expected {message:?} in {stderr}"
    );
}

/// DIMENSION 的 text_override：无 override（impact 读作 null）与 "<>" 都表示显示测量值，
/// expected_old 中 "" 与 "<>" 等价；不符时 got 为实际存储值
#[test]
fn text_override_angle_brackets_equal_empty() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    // 无 override 的尺寸以 "<>" 声明
    edit_ok(
        tmp.path(),
        "none-as-brackets",
        &f.path,
        &f.snapshot,
        json!([{"op": "set", "handle_hex": f.dimension, "text_override": "A",
                "expected_old": {"text_override": "<>"}}]),
        &tmp.path().join("none-as-brackets.dxf"),
    );

    let brackets_out = tmp.path().join("brackets.dxf");
    let brackets = edit_ok(
        tmp.path(),
        "brackets",
        &f.path,
        &f.snapshot,
        json!([{"op": "set", "handle_hex": f.dimension, "text_override": "<>"}]),
        &brackets_out,
    );
    assert_eq!(
        detail(&brackets, &f.dimension)["after"]["text_override"],
        "<>"
    );
    // 存储 "<>" 的尺寸以 "" 声明
    edit_ok(
        tmp.path(),
        "brackets-as-empty",
        &brackets_out,
        &brackets["snapshot_version"],
        json!([{"op": "set", "handle_hex": f.dimension, "text_override": "A",
                "expected_old": {"text_override": ""}}]),
        &tmp.path().join("brackets-as-empty.dxf"),
    );
    let stderr = edit_refused(
        tmp.path(),
        "brackets-z",
        &brackets_out,
        &brackets["snapshot_version"],
        json!([{"op": "set", "handle_hex": f.dimension, "text_override": "A",
                "expected_old": {"text_override": "Z"}}]),
        &tmp.path().join("brackets-z.dxf"),
    );
    assert!(
        stderr.contains(r#"InvalidArgs: operations[0]: expected_old mismatch: text_override expected "Z" got "<>""#),
        "{stderr}"
    );
}

#[test]
fn elevated_text_keeps_z_and_respects_locked_layer() {
    use acadrust::{DwgReader, DwgWriter, EntityType, Handle};
    let dir = hermetic_tempdir();
    let tmp = dir.path();
    let f = create(tmp, "dwg");
    let h = Handle::new(u64::from_str_radix(&f.text, 16).unwrap());
    let mut doc = DwgReader::from_file(&f.path).unwrap().read().unwrap();
    let Some(EntityType::Text(text)) = doc.get_entity_mut(h) else {
        panic!("expected text")
    };
    text.insertion_point.z = -12.5;
    let insert = text.insertion_point;
    for locked in [false, true] {
        doc.layers.get_mut("T").unwrap().flags.locked = locked;
        let src = tmp.join(format!("elevated-{locked}.dwg"));
        DwgWriter::write_to_file(&src, &doc).unwrap();
        let query = run_cli_json(
            tmp,
            "snapshot",
            &["query", path_str(&src), "--dependencies", &f.text, "--json"],
        );
        let ops = json!([{"op":"set", "handle_hex": f.text, "value":"revision"}]);
        let out = tmp.join(format!("result-{locked}.dwg"));
        if locked {
            let message = edit_refused(tmp, "locked", &src, &query["snapshot_version"], ops, &out);
            assert!(message.contains("locked"), "{message}");
        } else {
            edit_ok(tmp, "elevated", &src, &query["snapshot_version"], ops, &out);
            let back = DwgReader::from_file(&out).unwrap().read().unwrap();
            let Some(EntityType::Text(text)) = back.get_entity(h) else {
                panic!("lost text")
            };
            assert_eq!(text.insertion_point, insert);
            assert_eq!(text.value, "revision");
        }
    }
}

#[test]
fn label_override_does_not_rewrite_shared_dimension_graphics() {
    use acadrust::{DwgReader, DwgWriter, Handle};
    let dir = hermetic_tempdir();
    let tmp = dir.path();
    let f = create(tmp, "dwg");
    let h = Handle::new(u64::from_str_radix(&f.dimension, 16).unwrap());
    let mut doc = DwgReader::from_file(&f.path).unwrap().read().unwrap();
    let mut copy = doc.get_entity(h).unwrap().clone();
    copy.common_mut().handle = Handle::NULL;
    copy.common_mut().raw_record = None;
    doc.add_entity(copy).unwrap();
    let src = tmp.join("shared.dwg");
    DwgWriter::write_to_file(&src, &doc).unwrap();
    let query = run_cli_json(
        tmp,
        "snapshot",
        &[
            "query",
            path_str(&src),
            "--dependencies",
            &f.dimension,
            "--json",
        ],
    );
    let ops = json!([{"op":"set","handle_hex": f.dimension,"text_override":"revision"}]);
    let message = edit_refused(
        tmp,
        "shared",
        &src,
        &query["snapshot_version"],
        ops,
        &tmp.join("refused.dwg"),
    );
    assert!(message.contains("shared dimension block"), "{message}");
}
