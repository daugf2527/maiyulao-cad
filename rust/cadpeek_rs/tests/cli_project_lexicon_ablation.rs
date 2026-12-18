#![cfg(feature = "cli")]
//! 项目图词表（图纸角色、专业、设计总说明参数等）跟随统一消融开关 MAIYULAO_DISABLE_DOMAIN_LEXICONS
//! —— CLI 黑盒测试：同一目录分别在默认环境与开关置 1 的子进程中运行 `audit <dir> --json`。
//! 默认：设计总说明图的角色为 general_notes，global_design_params 含 concrete_grade = C35；
//! 消融：global_design_params 为空，每张图的角色为 unknown、专业为 general。
//! 合成图纸为全 ASCII 的手写 R12 DXF（只含 TEXT），写入临时目录的 proj/ 子目录；子进程清除所有
//! CADPEEK_* / MAIYULAO_* 变量后只按需设置开关，不使用 --context / --save-context，断言不依赖宿主路径。
use serde_json::Value;
use std::fs::File;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// CLI 调用的存活性上限（存活性检查，非性能断言）：实测两图目录 audit 约 0.1 s（debug 构建），60 s 远超 15×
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

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 图纸：$ACADVER AC1009、$INSUNITS 4（毫米），ENTITIES 中每行文字一个 TEXT（字高 2.5，逐行下移 10）
fn write_text_dxf(path: &Path, lines: &[&str]) {
    let mut body = dxf(&[
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70", "4",
        "0", "ENDSEC", "0", "SECTION", "2", "ENTITIES",
    ]);
    for (i, line) in lines.iter().enumerate() {
        let y = format!("{}", 100 - 10 * i as i64);
        body.push_str(&dxf(&[
            "0", "TEXT", "8", "0", "10", "0", "20", &y, "30", "0", "40", "2.5", "1", line,
        ]));
    }
    body.push_str(&dxf(&["0", "ENDSEC", "0", "EOF"]));
    std::fs::write(path, body).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

/// 有界运行 CLI：stdout / stderr 重定向到临时目录根部的文件，每 POLL 轮询 try_wait；超过 LIVENESS 先
/// kill + wait 回收再 panic。ablate 为 true 时设置 MAIYULAO_DISABLE_DOMAIN_LEXICONS=1。
/// 返回 (退出状态, stdout 文本, stderr 尾部)
fn run_cli(tmp: &Path, tag: &str, args: &[&str], ablate: bool) -> (ExitStatus, String, String) {
    let out_path = tmp.join(format!("{tag}.stdout"));
    let err_path = tmp.join(format!("{tag}.stderr"));
    let mut cmd = hermetic_cmd();
    if ablate {
        cmd.env("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1");
    }
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create stdout capture"))
        .stderr(File::create(&err_path).expect("create stderr capture"));
    let mut child = cmd.spawn().expect("spawn maiyulao-cad");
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

/// `audit <dir> --json`，断言成功退出并解析 JSON
fn audit_json(tmp: &Path, tag: &str, dir: &Path, ablate: bool) -> Value {
    let (exit, stdout, stderr) = run_cli(tmp, tag, &["audit", path_str(dir), "--json"], ablate);
    assert!(exit.success(), "{tag}: CLI exited with {:?}; stderr tail: {stderr}", exit.code());
    serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("{tag}: CLI stdout is not JSON: {e}; stderr tail: {stderr}"))
}

fn sheets(v: &Value) -> &Vec<Value> {
    v["project_graph"]["sheets"].as_array().expect("project_graph.sheets array")
}

#[test]
fn audit_project_graph_lexicons_follow_domain_ablation_switch() {
    let tmp = hermetic_tempdir();
    let proj = tmp.path().join("proj");
    std::fs::create_dir(&proj).expect("mkdir proj");
    write_text_dxf(
        &proj.join("notes.dxf"),
        &["GENERAL NOTES", "CONCRETE C35 FOR ALL SLABS", "REBAR HRB400E"],
    );
    write_text_dxf(&proj.join("plan.dxf"), &["1F FLOOR PLAN"]);

    let default = audit_json(tmp.path(), "default", &proj, false);
    assert_eq!(sheets(&default).len(), 2, "{default}");
    let params = default["project_graph"]["global_design_params"]
        .as_array()
        .expect("global_design_params array");
    assert!(
        params.iter().any(|p| p["category"] == "concrete_grade" && p["value"] == "C35"),
        "default run must extract concrete grade C35: {params:?}"
    );
    assert!(
        sheets(&default).iter().any(|s| s["role"] == "general_notes"),
        "default run must classify the notes sheet: {:?}",
        sheets(&default)
    );

    let ablated = audit_json(tmp.path(), "ablated", &proj, true);
    assert_eq!(sheets(&ablated).len(), 2, "{ablated}");
    assert_eq!(
        ablated["project_graph"]["global_design_params"],
        Value::Array(Vec::new()),
        "{ablated}"
    );
    for sheet in sheets(&ablated) {
        assert_eq!(sheet["role"], "unknown", "{sheet}");
        assert_eq!(sheet["discipline"], "general", "{sheet}");
    }
}
