#![cfg(feature = "cli")]
//! 降级提示 degraded_hints —— CLI / MCP 黑盒测试
//! 6 个读动词（inspect / query / measure / render / audit / diff）的结果中，degraded_hints 按下标与
//! degraded_reasons 一一对应并紧跟其后：reason_code 等于 cad_plugin_api 注册表 classify(原因串) 的码且不是
//! unclassified，message 为该码的注册表静态文本（不含路径分隔符），suggested_call 为 null，条目键序固定；
//! 没有 degraded_reasons 的对象不带 degraded_hints。检查范围：结果根对象、CLI {inspect, preview} 包络中的
//! 内层 inspect 对象，以及二者 layouts_data / layouts_inspected 的每个条目（更深的子对象不检查）。
//! 同一用例 CLI 与 MCP（core profile、协议 2024-11-05）的 degraded_hints 相等。
//! 合成样本在临时目录内生成（R12 DXF，全部 ASCII）：blocked/host.dxf 的外参指向 ../outside/child.dxf
//! （文件存在，但位于宿主目录之外，被默认外参沙箱拦截），missing/host.dxf 的外参指向不存在的
//! missing_child.dxf；render 另以不存在的 ctb 文件触发 ctb_unreadable。公开样本复制进临时目录后只校验
//! 不变量（不要求非空）。
//! 不使用 --context / --save-context；原因串可能内嵌临时目录路径，断言消息只输出原因串 '(' 之前的部分，
//! CLI 与 MCP 的错误文本以 <tmp> 占位临时目录后再输出。
use cad_plugin_api::reason_codes::{classify, ReasonCode};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// 6 个读动词（CLI 子命令名 = MCP 工具名去掉 cad_ 前缀）
const VERBS: [&str; 6] = ["inspect", "query", "measure", "render", "audit", "diff"];

/// 逐布局容器：其条目各自携带 degraded_reasons
const CONTAINERS: [&str; 2] = ["layouts_data", "layouts_inspected"];

/// 无外参的公开样本
const PUBLIC_SAMPLES: [&str; 3] = ["title_block-iso.dwg", "lineweights.dwg", "map-of-uae.dwg"];

/// 公开样本 xref_office：宿主图纸在前，其后是两个外参子图
const XREF_OFFICE: [&str; 3] = [
    "new-office-layout-with-xref.dwg",
    "Landscaping_REV1.dwg",
    "title-block.dwg",
];

fn public_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel)
}

/// 把文本中嵌入的临时目录绝对路径替换为 <tmp>（按 JSON 转义后的形式与原样各替换一次）
fn mask_tmp(text: &str, tmp: &Path) -> String {
    let quoted = serde_json::to_string(path_str(tmp)).expect("serialize tmp path");
    text.replace(&quoted[1..quoted.len() - 1], "<tmp>")
        .replace(path_str(tmp), "<tmp>")
}

/// 组码与值各占一行的 DXF 片段
fn dxf(items: &[&str]) -> String {
    items.iter().map(|item| format!("{item}\n")).collect()
}

/// R12 文件头：$ACADVER AC1009、$INSUNITS 4（毫米）
fn r12_header() -> String {
    dxf(&[
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1009", "9", "$INSUNITS", "70", "4",
        "0", "ENDSEC",
    ])
}

/// 合成 R12 宿主 dir/host.dxf：块 CHILD 为外参（70 = 4），经组码 1 引用 xref；
/// ENTITIES 中插入一次 CHILD，另有一条 LINE 与一个 TEXT "A"。返回宿主路径
fn write_host(dir: &Path, xref: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create host dir");
    let host = [
        r12_header(),
        dxf(&[
            "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "CHILD", "70", "4", "10", "0",
            "20", "0", "30", "0", "3", "CHILD", "1", xref, "0", "ENDBLK", "8", "0", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "INSERT", "8", "0", "2", "CHILD", "10", "0", "20",
            "0", "30", "0", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11", "10", "21",
            "10", "31", "0", "0", "TEXT", "8", "0", "10", "1", "20", "1", "30", "0", "40", "1", "1",
            "A", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    let path = dir.join("host.dxf");
    std::fs::write(&path, host).expect("write host.dxf");
    path
}

/// 与 write_host 同构但文件名可指定：循环外参对需要两个互相引用的宿主
fn write_named_host(dir: &Path, file_name: &str, xref: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("create host dir");
    let host = [
        r12_header(),
        dxf(&[
            "0", "SECTION", "2", "BLOCKS", "0", "BLOCK", "8", "0", "2", "CHILD", "70", "4", "10", "0",
            "20", "0", "30", "0", "3", "CHILD", "1", xref, "0", "ENDBLK", "8", "0", "0", "ENDSEC",
        ]),
        dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "INSERT", "8", "0", "2", "CHILD", "10", "0", "20",
            "0", "30", "0", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0", "11", "10", "21",
            "10", "31", "0", "0", "ENDSEC", "0", "EOF",
        ]),
    ]
    .concat();
    let path = dir.join(file_name);
    std::fs::write(&path, host).expect("write named host");
    path
}

/// (样本名, 宿主路径)：blocked 宿主的外参 ../outside/child.dxf 存在但在宿主目录之外（被默认外参沙箱拦截），
/// missing 宿主的外参 missing_child.dxf 不存在
fn stage_synthetic(tmp: &Path) -> [(&'static str, PathBuf); 2] {
    let outside = tmp.join("outside");
    std::fs::create_dir_all(&outside).expect("create outside dir");
    let child = r12_header()
        + dxf(&[
            "0", "SECTION", "2", "ENTITIES", "0", "LINE", "8", "0", "10", "0", "20", "0", "30", "0",
            "11", "5", "21", "5", "31", "0", "0", "ENDSEC", "0", "EOF",
        ])
        .as_str();
    std::fs::write(outside.join("child.dxf"), child).expect("write outside/child.dxf");
    [
        ("blocked", write_host(&tmp.join("blocked"), "../outside/child.dxf")),
        ("missing", write_host(&tmp.join("missing"), "missing_child.dxf")),
    ]
}

/// 公开样本整体复制进临时目录：3 个无外参样本，以及 xref_office 三件（同目录，外参按相对路径解析）；
/// 返回 (样本名, 宿主路径)
fn stage_public(tmp: &Path) -> Vec<(String, PathBuf)> {
    let mut samples: Vec<(String, PathBuf)> = PUBLIC_SAMPLES
        .iter()
        .map(|name| {
            let dst = tmp.join(name);
            std::fs::copy(public_fixture(name), &dst).unwrap_or_else(|e| panic!("stage {name}: {e}"));
            ((*name).to_owned(), dst)
        })
        .collect();
    let dir = tmp.join("xref_office");
    std::fs::create_dir_all(&dir).expect("create xref_office dir");
    for name in XREF_OFFICE {
        let rel = format!("xref_office/{name}");
        std::fs::copy(public_fixture(&rel), dir.join(name))
            .unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    }
    samples.push(("xref_office".to_owned(), dir.join(XREF_OFFICE[0])));
    samples
}

/// 读动词的 CLI 参数：render 输出到 out（临时目录内的 JPG），diff 为宿主自比较
fn cli_args<'a>(verb: &'a str, file: &'a str, out: &'a str) -> Vec<&'a str> {
    match verb {
        "render" => vec!["render", file, "-o", out, "--json"],
        "diff" => vec!["diff", file, file, "--json"],
        _ => vec![verb, file, "--json"],
    }
}

/// 运行 CLI 并断言成功退出，stdout 解析为 JSON（失败时 stderr 以 <tmp> 占位后输出）
fn cli_json(tag: &str, args: &[&str], tmp: &Path) -> Value {
    let out = hermetic_cmd().args(args).output().expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "{tag}: CLI failed with {:?}: {}",
        out.status.code(),
        mask_tmp(&String::from_utf8_lossy(&out.stderr), tmp)
    );
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{tag}: CLI stdout is not JSON: {e}"))
}

/// 原因串在第一个 '(' 之前的部分（括号内的参数可能含临时目录路径，不进入断言消息）
fn stem(reason: &str) -> &str {
    reason.split('(').next().unwrap_or_default()
}

/// 校验一个对象：有 degraded_reasons 时 degraded_hints 紧跟其后、等长，逐条键序恰为
/// reason_code, message, suggested_call，reason_code == classify(原因) 且不是 unclassified，
/// message 为该码的注册表静态文本且不含路径分隔符，suggested_call 为 null；
/// 没有 degraded_reasons 时不得有 degraded_hints。返回检查过的原因条数
fn check_object(tag: &str, obj: &Map<String, Value>) -> usize {
    if !obj.contains_key("degraded_reasons") {
        assert!(!obj.contains_key("degraded_hints"), "{tag}: degraded_hints without degraded_reasons");
        return 0;
    }
    assert!(obj.contains_key("degraded_hints"), "{tag}: degraded_reasons without degraded_hints");
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    let at = keys
        .iter()
        .position(|k| *k == "degraded_reasons")
        .expect("contains_key checked degraded_reasons");
    assert_eq!(
        keys.get(at + 1),
        Some(&"degraded_hints"),
        "{tag}: degraded_hints does not directly follow degraded_reasons"
    );
    let reasons = obj["degraded_reasons"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: degraded_reasons is not an array"));
    let hints = obj["degraded_hints"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: degraded_hints is not an array"));
    assert_eq!(hints.len(), reasons.len(), "{tag}: one hint per reason");
    for (i, (reason, hint)) in reasons.iter().zip(hints).enumerate() {
        let reason = reason
            .as_str()
            .unwrap_or_else(|| panic!("{tag}: degraded_reasons[{i}] is not a string"));
        let code = classify(reason);
        assert_ne!(
            code,
            ReasonCode::Unclassified,
            "{tag}: degraded_reasons[{i}] ({}) is not in the reason code registry",
            stem(reason)
        );
        let hint = hint
            .as_object()
            .unwrap_or_else(|| panic!("{tag}: degraded_hints[{i}] is not an object"));
        let hint_keys: Vec<&str> = hint.keys().map(String::as_str).collect();
        assert_eq!(hint_keys, ["reason_code", "message", "suggested_call"], "{tag}: degraded_hints[{i}] keys");
        assert_eq!(hint["reason_code"], code.as_str(), "{tag}: degraded_hints[{i}].reason_code");
        assert_eq!(hint["message"], code.message(), "{tag}: degraded_hints[{i}].message");
        let message = hint["message"].as_str().expect("message equals a registry string");
        assert!(
            !message.contains('/') && !message.contains('\\') && !message.contains(":\\"),
            "{tag}: degraded_hints[{i}].message names a path"
        );
        assert!(hint["suggested_call"].is_null(), "{tag}: degraded_hints[{i}].suggested_call is not null");
    }
    reasons.len()
}

/// 结果中要检查的对象：根对象；CLI {inspect, preview} 包络（根无 ok）另加内层 inspect 对象；
/// 以及二者 layouts_data / layouts_inspected 的每个条目
fn carriers<'a>(tag: &str, v: &'a Value) -> Vec<(String, &'a Map<String, Value>)> {
    let root = v
        .as_object()
        .unwrap_or_else(|| panic!("{tag}: result is not an object"));
    let mut tops = vec![(tag.to_owned(), root)];
    if !root.contains_key("ok") {
        let inner = root
            .get("inspect")
            .and_then(Value::as_object)
            .unwrap_or_else(|| panic!("{tag}: result has neither ok nor an inspect object"));
        tops.push((format!("{tag} .inspect"), inner));
    }
    let mut out = Vec::new();
    for (top_tag, top) in tops {
        for container in CONTAINERS {
            let Some(entries) = top.get(container) else {
                continue;
            };
            let entries = entries
                .as_array()
                .unwrap_or_else(|| panic!("{top_tag}: {container} is not an array"));
            for (i, entry) in entries.iter().enumerate() {
                let entry = entry
                    .as_object()
                    .unwrap_or_else(|| panic!("{top_tag}: {container}[{i}] is not an object"));
                out.push((format!("{top_tag} .{container}[{i}]"), entry));
            }
        }
        out.push((top_tag, top));
    }
    out
}

/// 对 carriers 中每个对象执行 check_object，返回检查过的原因总条数
fn check_hints(tag: &str, v: &Value) -> usize {
    carriers(tag, v)
        .into_iter()
        .map(|(t, obj)| check_object(&t, obj))
        .sum()
}

/// 结果对象：CLI inspect 包络取内层 inspect 对象，其余为根对象
fn result_object(v: &Value) -> &Value {
    if v.get("ok").is_some() {
        v
    } else {
        &v["inspect"]
    }
}

/// CLI 与 MCP 对比用：结果对象及其 layouts_data / layouts_inspected 条目的 degraded_hints（缺键为 None）
fn hint_arrays(v: &Value) -> Vec<Option<&Value>> {
    let result = result_object(v);
    let mut out = vec![result.get("degraded_hints")];
    for container in CONTAINERS {
        if let Some(entries) = result.get(container).and_then(Value::as_array) {
            out.extend(entries.iter().map(|e| e.get("degraded_hints")));
        }
    }
    out
}

/// 结果对象及其逐布局条目中全部提示的 reason_code
fn hint_codes(v: &Value) -> Vec<&str> {
    hint_arrays(v)
        .into_iter()
        .flatten()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|h| h.get("reason_code").and_then(Value::as_str))
        .collect()
}

#[test]
fn degraded_hints_mirror_reasons_for_six_verbs() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let hosts = stage_synthetic(root);
    let mut checked = [0usize; VERBS.len()];
    for ((name, host), trigger) in hosts.iter().zip(["xref_blocked_by_sandbox", "missing_xrefs"]) {
        let file = path_str(host);
        let mut host_codes: Vec<String> = Vec::new();
        for (slot, verb) in checked.iter_mut().zip(VERBS) {
            let tag = format!("{name} {verb}");
            let cli_out = root.join(format!("{name}-{verb}-cli.jpg"));
            let cli = cli_json(&format!("cli {tag}"), &cli_args(verb, file, path_str(&cli_out)), root);
            *slot += check_hints(&format!("cli {tag}"), &cli);
            host_codes.extend(hint_codes(&cli).into_iter().map(str::to_owned));
        }
        assert!(host_codes.iter().any(|c| c == trigger), "{name}: no {trigger} hint from any verb");
    }

    let (_, blocked) = &hosts[0];
    let file = path_str(blocked);
    let ctb = root.join("nope.ctb");
    let cli_out = root.join("ctb-cli.jpg");
    let cli = cli_json(
        "cli render ctb",
        &["render", file, "-o", path_str(&cli_out), "--ctb", path_str(&ctb), "--json"],
        root,
    );
    let render = VERBS.iter().position(|v| *v == "render").expect("render is a read verb");
    checked[render] += check_hints("cli render ctb", &cli);
    assert!(hint_codes(&cli).contains(&"ctb_unreadable"), "cli render ctb: no ctb_unreadable hint");

    for (verb, n) in VERBS.iter().zip(checked) {
        assert!(n >= 1, "{verb}: no degraded_reasons checked on either synthetic host");
    }
}

#[test]
fn degraded_hints_follow_projection_and_budget() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let [(_, blocked), _] = stage_synthetic(root);
    let file = path_str(&blocked);

    let cli = cli_json("cli inspect --fields bbox", &["inspect", file, "--fields", "bbox", "--json"], root);
    assert_eq!(check_hints("cli inspect --fields bbox", &cli), 0, "degraded_reasons checked");
    let obj = result_object(&cli).as_object().expect("result is an object");
    assert!(obj.contains_key("bbox"), "requested bbox missing");
    assert!(!obj.contains_key("degraded_reasons"), "unrequested degraded_reasons kept");
    assert!(!obj.contains_key("degraded_hints"), "unrequested degraded_hints kept");

    for field in ["degraded_reasons", "degraded_hints"] {
        let cli = cli_json(
            &format!("cli inspect --fields {field}"),
            &["inspect", file, "--fields", field, "--json"],
            root,
        );
        let tag = format!("cli inspect --fields {field}");
        assert!(check_hints(&tag, &cli) >= 1, "{tag}: no degraded_reasons checked");
        let obj = result_object(&cli).as_object().expect("result is an object");
        assert!(obj.contains_key("degraded_reasons"), "{tag}: degraded_reasons missing");
        assert!(obj.contains_key("degraded_hints"), "{tag}: degraded_hints missing");
        assert!(!obj.contains_key("active_layout"), "{tag}: unrequested active_layout kept");
    }

    let cli = cli_json(
        "cli inspect --budget-tokens 300",
        &["inspect", file, "--budget-tokens", "300", "--json"],
        root,
    );
    assert!(check_hints("cli inspect --budget-tokens 300", &cli) >= 1, "no degraded_reasons checked");
    let obj = result_object(&cli).as_object().expect("result is an object");
    assert!(obj.contains_key("budget_pruned"), "the budget pruned nothing");
    assert!(obj.contains_key("degraded_reasons"), "degraded_reasons pruned");
    assert!(obj.contains_key("degraded_hints"), "degraded_hints pruned");

    for (verb, container) in [
        ("audit", "layouts_data"),
        ("measure", "layouts_data"),
        ("inspect", "layouts_inspected"),
    ] {
        let cli = cli_json(
            &format!("cli {verb} --layout all"),
            &[verb, file, "--layout", "all", "--json"],
            root,
        );
        let tag = format!("cli {verb} --layout all");
        assert!(check_hints(&tag, &cli) >= 1, "{tag}: no degraded_reasons checked");
        let entries = result_object(&cli)
            .get(container)
            .and_then(Value::as_array)
            .unwrap_or_else(|| panic!("{tag}: {container} is not an array"));
        assert!(
            entries.iter().any(|e| e.get("degraded_hints").is_some()),
            "{tag}: no {container} entry carries degraded_hints"
        );
    }
}

#[test]
fn public_samples_keep_hint_invariants() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let samples = stage_public(root);
    for (index, (name, host)) in samples.iter().enumerate() {
        let file = path_str(host);
        for verb in VERBS {
            let tag = format!("{name} {verb}");
            let cli_out = root.join(format!("public-{index}-{verb}-cli.jpg"));
            let cli = cli_json(&format!("cli {tag}"), &cli_args(verb, file, path_str(&cli_out)), root);
            check_hints(&format!("cli {tag}"), &cli);
        }
    }
}

/// 核心动词 measure --loops / measure 在 blocked 与 missing 合成宿主上：结果根对象带 degraded_reasons，
/// 且满足 check_object 不变量（degraded_hints 紧跟其后、逐条对应）
#[test]
fn legacy_loops_and_stats_carry_hints() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    for (name, host) in stage_synthetic(root) {
        let file = path_str(&host);
        for (label, args) in [
            ("measure --loops", vec!["measure", file, "--loops", "--json"]),
            ("measure", vec!["measure", file, "--json"]),
        ] {
            let tag = format!("cli {name} {label}");
            let v = cli_json(&tag, &args, root);
            let obj = v
                .as_object()
                .unwrap_or_else(|| panic!("{tag}: result is not an object"));
            assert!(obj.contains_key("degraded_reasons"), "{tag}: degraded_reasons missing");
            check_object(&tag, obj);
        }
    }
}

/// 原因串数组中每条的 stem（断言消息用，不输出括号内可能含临时路径的参数）
fn reason_stems(v: &Value) -> Vec<&str> {
    v.as_array()
        .map(|reasons| reasons.iter().map(|r| stem(r.as_str().unwrap_or_default())).collect())
        .unwrap_or_default()
}

/// CLI 流式完整输出（inspect --full --json，不带 --fields / --include-entities / --budget-tokens）是类型化结构、
/// 不经 attach_agent_fields（blocked 宿主）：内层 inspect 对象满足 check_hints 不变量且检查到的原因 ≥ 1；复制内层
/// 对象后以其自身 doc_id 调用 attach_agent_fields，序列化逐字节不变；包络根（顶层对象）没有 degraded_hints；内层
/// degraded_reasons 与 degraded_hints 分别等于 Value 路径（同一宿主 CLI 非流式 inspect --json 的内层 inspect 对象、
/// MCP cad_inspect {file} 的根对象）的对应值
#[test]
fn inspect_full_streaming_carries_hints() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let [(_, blocked), _] = stage_synthetic(root);
    let file = path_str(&blocked);

    let streamed = cli_json("cli inspect --full", &["inspect", file, "--full", "--json"], root);
    let envelope = streamed
        .as_object()
        .expect("cli inspect --full: result is not an object");
    assert!(!envelope.contains_key("ok"), "cli inspect --full: the envelope root has ok");
    assert!(
        !envelope.contains_key("degraded_hints"),
        "cli inspect --full: the envelope root carries degraded_hints"
    );
    assert!(envelope.contains_key("inspect"), "cli inspect --full: no inner inspect object");
    let inner = &streamed["inspect"];
    let tag = "cli inspect --full .inspect";
    assert!(check_hints(tag, inner) >= 1, "{tag}: no degraded_reasons checked");
    let mut copy = inner.clone();
    _rust_core::doc_identity::attach_agent_fields(&mut copy, inner.get("doc_id").and_then(Value::as_str));
    let after = serde_json::to_string(&copy).expect("serialize copy");
    let before = serde_json::to_string(inner).expect("serialize inner inspect object");
    assert!(after == before, "{tag}: attach_agent_fields is not a fixed point of the streaming output");

    let plain = cli_json("cli inspect", &["inspect", file, "--json"], root);
    let obj = plain["inspect"].as_object().expect("cli inspect --json .inspect is an object");
    for key in ["degraded_reasons", "degraded_hints"] {
        assert!(obj.contains_key(key), "cli inspect --json .inspect: no {key}");
    }
    assert!(
        obj["degraded_reasons"] == inner["degraded_reasons"],
        "cli inspect --json .inspect: degraded_reasons {:?} differ from the streaming output {:?}",
        reason_stems(&obj["degraded_reasons"]),
        reason_stems(&inner["degraded_reasons"])
    );
    assert_eq!(
        obj["degraded_hints"], inner["degraded_hints"],
        "cli inspect --json .inspect: degraded_hints differ from the streaming output"
    );
}

/// 循环外参 a↔b：inspect / query / measure 的 degraded_reasons 必须含 xref_cycle_truncated(n)，
/// 且 degraded_hints 的 reason_code 走注册表分类为 xref_cycle_truncated（不是 unclassified）。
/// 对抗面：①非循环的正常外参宿主不得出现该标签（防误报）；②沙箱拦截宿主不得出现该标签
/// （拦截与循环是不同原因族，不可混淆）
#[test]
fn xref_cycle_truncated_surfaced_and_classified() {
    let tmp = hermetic_tempdir();
    let root = tmp.path();
    let dir = root.join("cyc");
    let a = write_named_host(&dir, "a.dxf", "b.dxf");
    write_named_host(&dir, "b.dxf", "a.dxf");

    for verb in ["inspect", "query", "measure"] {
        let file = path_str(&a).to_string();
        let args = cli_args(verb, &file, "");
        let cli = cli_json(&format!("cli {verb} cycle"), &args, root);
        let scoped = cli.get(verb).unwrap_or(&cli);
        let reasons = scoped
            .get("degraded_reasons")
            .or_else(|| cli.get("degraded_reasons"))
            .and_then(|v| v.as_array())
            .unwrap_or_else(|| panic!("{verb}: degraded_reasons missing"))
            .iter()
            .filter_map(|r| r.as_str())
            .collect::<Vec<_>>();
        assert!(
            reasons.iter().any(|r| r.starts_with("xref_cycle_truncated(")),
            "{verb}: no xref_cycle_truncated in {reasons:?}"
        );
        let codes = hint_codes(&cli);
        assert!(
            codes.contains(&"xref_cycle_truncated"),
            "{verb}: reason_code must classify through the registry, got {codes:?}"
        );
        assert!(
            !codes.contains(&"unclassified"),
            "{verb}: cycle must not fall through to unclassified"
        );
    }

    // 对抗①：b.dxf 改引用不存在的图纸——缺失不是循环，不得贴循环标签
    let solo = root.join("solo");
    let missing_host = write_named_host(&solo, "solo.dxf", "nonexistent_child.dxf");
    let file = path_str(&missing_host).to_string();
    let args = cli_args("inspect", &file, "");
    let cli = cli_json("cli inspect non-cyclic", &args, root);
    let reasons = cli["inspect"]["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().filter_map(|r| r.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        !reasons.iter().any(|r| r.starts_with("xref_cycle_truncated(")),
        "missing xref must not be labelled a cycle: {reasons:?}"
    );

    // 对抗②：沙箱拦截宿主不得贴循环标签
    let hosts = stage_synthetic(root);
    let (_, blocked) = &hosts[0];
    let file = path_str(blocked).to_string();
    let args = cli_args("inspect", &file, "");
    let cli = cli_json("cli inspect blocked", &args, root);
    let reasons = cli["inspect"]["degraded_reasons"]
        .as_array()
        .map(|a| a.iter().filter_map(|r| r.as_str()).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        !reasons.iter().any(|r| r.starts_with("xref_cycle_truncated(")),
        "sandbox-blocked xref must not be labelled a cycle: {reasons:?}"
    );
}
