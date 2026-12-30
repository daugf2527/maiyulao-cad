#![cfg(feature = "cli")]
//! doctor 对已移除环境变量的提示 —— CLI 黑盒测试（#937 复核）
//!
//! 外置笔画 OCR sidecar 已移除，`MAIYULAO_OCR_SIDECAR` / `CADPEEK_OCR_SIDECAR` 不再被读取。
//! * 未设置时 doctor JSON 不出现 `retired_env_vars`，`fonts` 仍是最后一个顶层键；
//! * 仍设置（含空值）时 doctor JSON 在 `fonts` 之前列出 `retired_env_vars`（name / status=ignored /
//!   note），文本输出追加一行 `Retired env`。
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

fn run_doctor(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd
        .current_dir(dir)
        .arg("doctor")
        .args(args)
        .envs(env.iter().copied())
        .output()
        .expect("run maiyulao-cad doctor");
    assert!(out.status.success(), "doctor failed: {}", String::from_utf8_lossy(&out.stderr));
    out
}

fn doctor_json(dir: &Path, env: &[(&str, &str)]) -> Value {
    serde_json::from_slice(&run_doctor(dir, &["--json"], env).stdout).expect("doctor json")
}

fn keys(v: &Value) -> Vec<&str> {
    v.as_object().expect("object").keys().map(String::as_str).collect()
}

#[test]
fn doctor_is_silent_when_no_retired_variable_is_set() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let doctor = doctor_json(tmp.path(), &[]);
    assert!(doctor.get("retired_env_vars").is_none(), "{doctor}");
    assert_eq!(keys(&doctor).last().copied(), Some("fonts"));
    let text = String::from_utf8_lossy(&run_doctor(tmp.path(), &[], &[]).stdout).into_owned();
    assert!(!text.contains("Retired env"), "{text}");
}

#[test]
fn doctor_flags_ocr_sidecar_variables_that_are_still_set() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let env = [("MAIYULAO_OCR_SIDECAR", "/opt/ocr_worker"), ("CADPEEK_OCR_SIDECAR", "")];
    let doctor = doctor_json(tmp.path(), &env);
    let ks = keys(&doctor);
    assert_eq!(ks.last().copied(), Some("fonts"));
    assert_eq!(ks[ks.len() - 2], "retired_env_vars");
    let retired = doctor["retired_env_vars"].as_array().expect("retired_env_vars array");
    let names: Vec<&str> = retired.iter().filter_map(|v| v["name"].as_str()).collect();
    assert_eq!(names, ["MAIYULAO_OCR_SIDECAR", "CADPEEK_OCR_SIDECAR"]);
    for v in retired {
        assert_eq!(v["status"], "ignored", "{v}");
        let note = v["note"].as_str().unwrap_or_default();
        assert!(note.contains("removed") && note.contains("stroked_text_rois"), "{v}");
    }

    let text = String::from_utf8_lossy(&run_doctor(tmp.path(), &[], &env[..1]).stdout).into_owned();
    assert!(text.contains("Retired env : MAIYULAO_OCR_SIDECAR is set but ignored."), "{text}");
    assert!(!text.contains("CADPEEK_OCR_SIDECAR"), "{text}");
}
