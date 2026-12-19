#![cfg(feature = "cli")]
//! 编辑的闭世界检查 expected_changes —— CLI 黑盒测试
//! - 暂存输出后用 diff 动词比较源文件与暂存文件（Model），diff 报告的句柄按“句柄存在性”归一：
//!   源与暂存的顶层 Model 句柄集合都含 → modified，仅暂存 → added，仅源 → removed；
//!   三个集合必须与声明逐一相等，否则以 `LOSSY_WRITE_REFUSED: expected_changes mismatch` 拒绝，
//!   不创建输出文件、不残留 `.cad-review-` 暂存文件；dry_run 同样执行。
//! - 声明时响应带 closed_world；不声明时响应没有 closed_world 键，diff 的 --json 输出不含内存字段。
//! - diff 与写入共用同一读取器，这里验证的是不变量，不是独立 oracle。
//! 夹具：`annotate --create` 在临时目录内合成 TEXT 'ALPHA' 与 LINE (0,0)-(1000,0)（DXF、DWG），
//! 以及仓库合成夹具 tests/fixtures/torture_master.dxf 的副本。断言不依赖宿主路径，
//! 失败消息中的 stderr 以 <tmp> 占位临时目录。
use acadrust::{DxfReader, EntityType, Handle};
use serde_json::{json, Value};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// CLI 调用的存活性上限（存活性检查，非性能断言）：单次 create / edit / diff 在 debug 构建下远低于 1 s
const LIVENESS: Duration = Duration::from_secs(60);

/// 轮询子进程退出的间隔
const POLL: Duration = Duration::from_millis(20);

/// 失败消息中引用的 stderr 尾部字节数
const STDERR_TAIL_BYTES: usize = 2000;

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量
fn hermetic_cmd() -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd
}

/// 测试临时目录：根部放一个空的 .git 目录，作为 .maiyulao-context.toml 向上查找的边界
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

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

/// run_cli 并断言成功退出，返回 (stdout 原文, 解析后的 JSON)
fn run_cli_raw(tmp: &Path, tag: &str, args: &[&str]) -> (String, Value) {
    let (exit, stdout, stderr) = run_cli(tmp, tag, args);
    assert!(
        exit.success(),
        "{tag}: CLI exited with {:?}; stderr tail: {stderr}",
        exit.code()
    );
    let v = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{tag}: CLI stdout is not JSON: {e}; stderr tail: {stderr}"));
    (stdout, v)
}

fn run_cli_json(tmp: &Path, tag: &str, args: &[&str]) -> Value {
    run_cli_raw(tmp, tag, args).1
}

/// 合成图纸：TEXT 'ALPHA' 与 LINE (0,0)-(1000,0) 的句柄
struct Fixture {
    path: PathBuf,
    snapshot: Value,
    text: String,
    line: String,
}

fn create(tmp: &Path, ext: &str) -> Fixture {
    let spec = tmp.join(format!("create-{ext}.json"));
    let drawing = json!({
        "units": "mm",
        "entities": [
            {"type": "text", "at": [0, 200], "value": "ALPHA", "height": 50},
            {"type": "line", "from": [0, 0], "to": [1000, 0]}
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
    let find = |etype: &str| {
        entities
            .iter()
            .find(|e| e["etype"] == etype)
            .and_then(|e| e["handle_hex"].as_str())
            .unwrap_or_else(|| panic!("created {etype} handle in {created}"))
            .to_owned()
    };
    Fixture {
        text: find("TEXT"),
        line: find("LINE"),
        snapshot: created["snapshot_version"].clone(),
        path,
    }
}

/// torture_master.dxf 的临时副本及其 snapshot_version（取自 query）
fn torture_copy(tmp: &Path) -> (PathBuf, Value) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/torture_master.dxf");
    let copy = tmp.join("torture.dxf");
    std::fs::copy(&fixture, &copy).expect("copy torture_master.dxf");
    let q = run_cli_json(
        tmp,
        "torture-query",
        &["query", path_str(&copy), "--layout", "Model", "--json"],
    );
    let snapshot = q["snapshot_version"].clone();
    assert!(snapshot.is_string(), "query snapshot_version: {q}");
    (copy, snapshot)
}

/// 写入编辑请求，返回 annotate --edit 的参数
fn edit_args(tmp: &Path, tag: &str, src: &Path, request: &Value, out: &Path) -> Vec<String> {
    let spec = tmp.join(format!("{tag}.edit.json"));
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

/// 编辑请求：extra 的键合并到请求顶层
fn request(snapshot: &Value, ops: Value, extra: Value) -> Value {
    let mut r = json!({"snapshot_version": snapshot, "operations": ops});
    for (k, v) in extra.as_object().expect("extra object") {
        r[k] = v.clone();
    }
    r
}

/// 编辑成功：返回 (stdout 原文, JSON)
fn edit_ok(tmp: &Path, tag: &str, src: &Path, request: &Value, out: &Path) -> (String, Value) {
    let args = edit_args(tmp, tag, src, request, out);
    run_cli_raw(
        tmp,
        tag,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

/// 编辑被拒：返回 stderr，并断言输出文件与暂存文件都不存在
fn edit_refused(tmp: &Path, tag: &str, src: &Path, request: &Value, out: &Path) -> String {
    let args = edit_args(tmp, tag, src, request, out);
    let (exit, stdout, stderr) = run_cli(
        tmp,
        tag,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert!(
        !exit.success(),
        "{tag}: CLI unexpectedly succeeded; stdout: {stdout}"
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

/// closed_world 中某集合的句柄列表
fn set_of(v: &Value, set: &str) -> Vec<String> {
    v["closed_world"][set]
        .as_array()
        .unwrap_or_else(|| panic!("closed_world.{set} array in {v}"))
        .iter()
        .map(|h| h.as_str().expect("handle string").to_owned())
        .collect()
}

fn spline_at<'a>(doc: &'a acadrust::CadDocument, h: u64) -> &'a acadrust::entities::Spline {
    match doc.get_entity(Handle::new(h)) {
        Some(EntityType::Spline(s)) => s,
        _ => panic!("handle {h:X} is not a SPLINE"),
    }
}

#[test]
fn text_edit_exact_expected_changes_publishes() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let f = create(tmp.path(), ext);
        let out = tmp.path().join(format!("exact.{ext}"));
        let (_, v) = edit_ok(
            tmp.path(),
            &format!("exact-{ext}"),
            &f.path,
            &request(
                &f.snapshot,
                json!([{"op": "set", "handle_hex": f.text, "value": "BETA"}]),
                json!({"expected_changes": {"modified": [f.text]}}),
            ),
            &out,
        );
        assert_eq!(v["published"], true, "{ext}: {v}");
        assert_eq!(
            v["closed_world"],
            json!({"basis": "diff", "modified": [f.text], "added": [], "removed": [],
                   "representation_only": 0, "unresolved": 0}),
            "{ext}: {v}"
        );
        assert!(out.exists(), "{ext}: output missing");
    }
}

#[test]
fn undeclared_change_refuses_without_output() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let f = create(tmp.path(), ext);
        let stderr = edit_refused(
            tmp.path(),
            &format!("undeclared-{ext}"),
            &f.path,
            &request(
                &f.snapshot,
                json!([{"op": "set", "handle_hex": f.text, "value": "BETA"}]),
                json!({"expected_changes": {"modified": []}}),
            ),
            &tmp.path().join(format!("undeclared.{ext}")),
        );
        let message = format!(
            "LOSSY_WRITE_REFUSED: expected_changes mismatch: modified expected [] got [{}]",
            f.text
        );
        assert!(stderr.contains(&message), "{ext}: expected {message:?} in {stderr}");
    }
}

#[test]
fn extra_declaration_refuses() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    // LINE 未被修改，却声明为 modified
    let stderr = edit_refused(
        tmp.path(),
        "extra",
        &f.path,
        &request(
            &f.snapshot,
            json!([{"op": "set", "handle_hex": f.text, "value": "BETA"}]),
            json!({"expected_changes": {"modified": [f.text, f.line]}}),
        ),
        &tmp.path().join("extra.dxf"),
    );
    assert!(
        stderr.contains("LOSSY_WRITE_REFUSED: expected_changes mismatch: modified expected ["),
        "{stderr}"
    );
}

#[test]
fn add_with_batch_id_and_delete() {
    let tmp = hermetic_tempdir();
    for ext in ["dxf", "dwg"] {
        let f = create(tmp.path(), ext);
        let (_, v) = edit_ok(
            tmp.path(),
            &format!("add-delete-{ext}"),
            &f.path,
            &request(
                &f.snapshot,
                json!([
                    {"op": "add", "type": "line", "id": "new", "from": [0, 500], "to": [100, 500]},
                    {"op": "delete", "etype": "LINE", "handle_hex": f.line}
                ]),
                json!({"expected_changes": {"added": ["new"], "removed": [f.line]}}),
            ),
            &tmp.path().join(format!("add-delete.{ext}")),
        );
        assert_eq!(v["published"], true, "{ext}: {v}");
        let new_handle = v["changes"]
            .as_array()
            .expect("changes array")
            .iter()
            .find(|c| c["id"] == "new")
            .and_then(|c| c["handle_hex"].as_str())
            .unwrap_or_else(|| panic!("{ext}: change for id new in {v}"))
            .to_owned();
        assert_eq!(set_of(&v, "added"), vec![new_handle], "{ext}: {v}");
        assert_eq!(set_of(&v, "removed"), vec![f.line.clone()], "{ext}: {v}");
        assert!(set_of(&v, "modified").is_empty(), "{ext}: {v}");
    }
}

/// 删除 LINE 后在原位附近新增 LINE：diff 按几何把两者配成一条 modified（只带新句柄），
/// closed_world 仍按句柄存在性报告 added [新句柄] 与 removed [旧句柄]
#[test]
fn nearby_replacement_reports_added_and_removed() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    let out = tmp.path().join("replace.dxf");
    let (_, v) = edit_ok(
        tmp.path(),
        "replace",
        &f.path,
        &request(
            &f.snapshot,
            json!([
                {"op": "add", "type": "line", "id": "new", "from": [0, 0], "to": [1000, 1]},
                {"op": "delete", "etype": "LINE", "handle_hex": f.line}
            ]),
            json!({"expected_changes": {"added": ["new"], "removed": [f.line]}}),
        ),
        &out,
    );
    let new_handle = v["changes"]
        .as_array()
        .expect("changes array")
        .iter()
        .find(|c| c["id"] == "new")
        .and_then(|c| c["handle_hex"].as_str())
        .unwrap_or_else(|| panic!("change for id new in {v}"))
        .to_owned();
    assert_eq!(set_of(&v, "added"), vec![new_handle.clone()], "{v}");
    assert_eq!(set_of(&v, "removed"), vec![f.line.clone()], "{v}");
    assert!(set_of(&v, "modified").is_empty(), "{v}");
    let d = run_cli_json(
        tmp.path(),
        "replace-diff",
        &["diff", path_str(&f.path), path_str(&out), "--json"],
    );
    assert_eq!(
        (&d["modified"], &d["added"], &d["removed"]),
        (&json!(1), &json!(0), &json!(0)),
        "{d}"
    );
    assert_eq!(d["changes"][0]["handle"], new_handle.as_str(), "{d}");
}

#[test]
fn dry_run_runs_closed_world() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    let ops = json!([{"op": "set", "handle_hex": f.text, "value": "BETA"}]);
    let stderr = edit_refused(
        tmp.path(),
        "dry-bad",
        &f.path,
        &request(
            &f.snapshot,
            ops.clone(),
            json!({"dry_run": true, "expected_changes": {"modified": [f.line]}}),
        ),
        &tmp.path().join("dry-bad.dxf"),
    );
    assert!(
        stderr.contains("LOSSY_WRITE_REFUSED: expected_changes mismatch: modified expected ["),
        "{stderr}"
    );

    let out = tmp.path().join("dry-ok.dxf");
    let (_, v) = edit_ok(
        tmp.path(),
        "dry-ok",
        &f.path,
        &request(
            &f.snapshot,
            ops,
            json!({"dry_run": true, "expected_changes": {"modified": [f.text]}}),
        ),
        &out,
    );
    assert_eq!(v["published"], false, "{v}");
    assert_eq!(v["out_path"], Value::Null, "{v}");
    assert_eq!(set_of(&v, "modified"), vec![f.text.clone()], "{v}");
    assert!(!out.exists(), "dry_run published its output");
}

/// torture_master 上单个可见 TEXT 的编辑：diff 只报告该 TEXT。
/// SPLINE A6 在源图中只有拟合点，写回后变为控制点；diff 的 SPLINE 几何由
/// crate::curves::spline_controls 计算（仅拟合点时由拟合点推导控制点），首轮精确签名比较
/// 判为 unchanged；representation_only 只来自 LINE/LWPOLYLINE 的 explode/join 比较，
/// 所以 SPLINE 既不在 modified 也不在 representation_only 是预期行为。
#[test]
fn torture_master_single_text_edit_is_exact() {
    let tmp = hermetic_tempdir();
    let (copy, snapshot) = torture_copy(tmp.path());
    let out = tmp.path().join("torture-out.dxf");
    let (_, v) = edit_ok(
        tmp.path(),
        "torture-edit",
        &copy,
        &request(
            &snapshot,
            json!([{"op": "set", "handle_hex": "99", "value": "CLOSED-WORLD-Ω测"}]),
            json!({"expected_changes": {"modified": ["99"]}}),
        ),
        &out,
    );
    assert_eq!(v["published"], true, "{v}");
    assert_eq!(set_of(&v, "modified"), vec!["99".to_owned()], "{v}");
    assert!(set_of(&v, "added").is_empty(), "{v}");
    assert!(set_of(&v, "removed").is_empty(), "{v}");
    assert_eq!(v["closed_world"]["representation_only"], 0, "{v}");
    for set in ["modified", "added", "removed"] {
        assert!(
            !set_of(&v, set).iter().any(|h| h == "A6"),
            "SPLINE A6 in closed_world.{set}: {v}"
        );
    }

    let d = run_cli_json(
        tmp.path(),
        "torture-diff",
        &[
            "diff",
            path_str(&copy),
            path_str(&out),
            "--layout",
            "Model",
            "--json",
        ],
    );
    assert_eq!(d["modified"], 1, "{d}");
    assert_eq!(d["added"], 0, "{d}");
    assert_eq!(d["removed"], 0, "{d}");
    assert_eq!(d["representation_only_changes"], json!([]), "{d}");
    assert_eq!(d["changes"][0]["handle"], "99", "{d}");
    for list in ["changes", "representation_only_changes"] {
        assert!(
            !d[list]
                .as_array()
                .expect("diff list")
                .iter()
                .any(|c| c["handle"] == "A6"),
            "SPLINE A6 in diff {list}: {d}"
        );
    }

    // 写回确实把 A6 由拟合点改写为控制点
    let source = DxfReader::from_file(&copy).unwrap().read().unwrap();
    let source_spline = spline_at(&source, 0xA6);
    assert!(source_spline.control_points.is_empty(), "source A6 control points");
    assert!(!source_spline.fit_points.is_empty(), "source A6 fit points");
    let written = DxfReader::from_file(&out).unwrap().read().unwrap();
    assert!(
        !spline_at(&written, 0xA6).control_points.is_empty(),
        "written A6 control points"
    );
}

/// TEXT 98 在冻结图层上，diff 看不到它：声明为 modified 会被拒（fail closed）
#[test]
fn invisible_entity_edit_fails_closed() {
    let tmp = hermetic_tempdir();
    let (copy, snapshot) = torture_copy(tmp.path());
    let stderr = edit_refused(
        tmp.path(),
        "frozen",
        &copy,
        &request(
            &snapshot,
            json!([{"op": "set", "handle_hex": "98", "value": "X"}]),
            json!({"expected_changes": {"modified": ["98"]}}),
        ),
        &tmp.path().join("frozen.dxf"),
    );
    assert!(
        stderr.contains("LOSSY_WRITE_REFUSED: expected_changes mismatch: modified expected [98] got []"),
        "{stderr}"
    );
}

#[test]
fn response_unchanged_without_expected_changes() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    let out = tmp.path().join("plain.dxf");
    let (_, v) = edit_ok(
        tmp.path(),
        "plain",
        &f.path,
        &request(
            &f.snapshot,
            json!([{"op": "set", "handle_hex": f.text, "value": "BETA"}]),
            json!({}),
        ),
        &out,
    );
    assert_eq!(v["published"], true, "{v}");
    assert!(
        !v.as_object().expect("object").contains_key("closed_world"),
        "{v}"
    );
    let (raw, d) = run_cli_raw(
        tmp.path(),
        "plain-diff",
        &["diff", path_str(&f.path), path_str(&out), "--json"],
    );
    assert_eq!(d["modified"], 1, "{d}");
    assert!(!raw.contains("source_handle"), "{raw}");
}

#[test]
fn invalid_declarations_refuse_before_staging() {
    let tmp = hermetic_tempdir();
    let f = create(tmp.path(), "dxf");
    let ops = json!([{"op": "set", "handle_hex": f.text, "value": "BETA"}]);
    let cases = [
        (
            "unknown-id",
            json!({"added": ["nope"]}),
            "InvalidArgs: expected_changes.added: unknown or forward reference nope".to_owned(),
        ),
        (
            "duplicate",
            json!({"modified": [f.text, f.text]}),
            format!("InvalidArgs: expected_changes.modified: duplicate {}", f.text),
        ),
        (
            "both-sets",
            json!({"modified": [f.text], "removed": [f.text]}),
            format!(
                "InvalidArgs: expected_changes: {} listed in both modified and removed",
                f.text
            ),
        ),
        (
            "unknown-key",
            json!({"changed": []}),
            "unknown field `changed`".to_owned(),
        ),
    ];
    for (tag, declared, message) in cases {
        let stderr = edit_refused(
            tmp.path(),
            tag,
            &f.path,
            &request(&f.snapshot, ops.clone(), json!({"expected_changes": declared})),
            &tmp.path().join(format!("{tag}.dxf")),
        );
        assert!(stderr.contains(&message), "{tag}: expected {message:?} in {stderr}");
    }
}
