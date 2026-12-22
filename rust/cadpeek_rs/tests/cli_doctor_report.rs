#![cfg(feature = "cli")]
//! doctor 运行时报告与引擎版本 —— CLI 黑盒测试（子进程 `maiyulao-cad doctor`）。
//! 契约：doctor --json 只增键：既有 12 个顶层键之后依次为 identity_fastpath、cache_budgets、xref_policy、mcp、
//! ablation，与 `schema doctor --json` 的 json_output_keys 逐项相等。engines 既有串的版本来自 Cargo.lock，
//! 格式与精度保持 v11.3.1（parser 与 topology 用完整版本，rasterizer、vector_pdf、spatial_index 只取
//! major.minor）；engines 末尾新增 parser_git_rev（解析器 git 源 '#' 之后的完整提交哈希）与 font_raster；
//! version 等于 CORE_VERSION。运行时字段与生产路径读取同一组环境变量，默认值、覆盖值与
//! --allow-external-xrefs 都如实反映；输出只含策略类别、数值与布尔开关，不含任何路径，doctor 也不创建
//! 环境变量中配置的目录。
//! 期望版本由测试逐行扫描 Cargo.lock 独立推导，不依赖 build.rs 的实现。
//! 子进程清除所有 CADPEEK_* / MAIYULAO_* 变量后按需设置，在根部带空 .git 的临时目录中运行；
//! 断言消息中的临时路径先以 <tmp> 占位。
use serde_json::{Map, Value};
use std::path::Path;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// doctor --json 的顶层键序（以测试内常量为准）：v11.3.1 的 12 个键之后是 5 个运行时键
const DOCTOR_KEYS: [&str; 18] = [
    "ok",
    "version",
    "build_id",
    "git_head",
    "src_hash",
    "runtime",
    "rayon_threads",
    "allocator",
    "python_required",
    "oda_required",
    "engines",
    "cjk_font_detected",
    "identity_fastpath",
    "cache_budgets",
    "xref_policy",
    "mcp",
    "ablation",
    "fonts",
];

/// engines 的键序：v11.3.1 的 10 个键之后是 parser_git_rev 与 font_raster
const ENGINE_KEYS: [&str; 12] = [
    "parser",
    "rasterizer",
    "vector_pdf",
    "topology",
    "spatial_index",
    "ctb_parser",
    "cad_plugin_api",
    "cad_enablers",
    "cad_standards",
    "cad_sidecar",
    "parser_git_rev",
    "font_raster",
];

/// 文本输出逐行的标签（以测试内常量为准）：v11.3.1 的 7 行之后依次为 6 行运行时信息，最后仍是 CJK Font 行
const TEXT_LABELS: [&str; 17] = [
    "cadpeek-rs ",
    "Runtime     : ",
    "Allocator   : ",
    "Parser      : ",
    "Rasterizer  : ",
    "Vector PDF  : ",
    "Topology    : ",
    "Font raster : ",
    "XREF policy : ",
    "MCP         : ",
    "Caches      : ",
    "Identity    : ",
    "Ablation    : ",
    "CJK Font    : ",
    "SHX dirs    : ",
    "TTF font    : ",
    "Font setup  : ",
];

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量（如 CADPEEK_XREF_ROOT / CADPEEK_DOC_CACHE_MB），
/// 工作目录设为 dir
fn hermetic_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new(BIN);
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy();
        if k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_") {
            cmd.env_remove(&key);
        }
    }
    cmd.current_dir(dir).stdin(Stdio::null());
    cmd
}

/// 测试临时目录：根部放一个空的 .git 目录（CLI 向上查找 .maiyulao-context.toml 时在此停止）
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

fn path_str(p: &Path) -> &str {
    p.to_str().expect("utf-8 path")
}

/// 把文本中的临时目录路径（原样与规范化两种写法）替换为 <tmp>
fn mask(text: &str, tmp: &Path) -> String {
    let mut masked = text.replace(path_str(tmp), "<tmp>");
    if let Ok(canonical) = tmp.canonicalize() {
        masked = masked.replace(path_str(&canonical), "<tmp>");
    }
    masked
}

/// 在 dir 中以封闭环境再加 env 运行，要求退出码 0
fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let out = hermetic_cmd(dir)
        .args(args)
        .envs(env.iter().copied())
        .output()
        .unwrap_or_else(|e| panic!("run maiyulao-cad {args:?}: {e}"));
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} exited with {}: {}",
        out.status,
        mask(&String::from_utf8_lossy(&out.stderr), dir)
    );
    out
}

fn parse_object(stdout: &[u8], what: &str) -> Map<String, Value> {
    match serde_json::from_slice(stdout) {
        Ok(Value::Object(map)) => map,
        Ok(_) => panic!("{what} stdout is not a JSON object"),
        Err(e) => panic!("{what} stdout is not JSON ({e})"),
    }
}

fn run_json(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Map<String, Value> {
    parse_object(&run(dir, args, env).stdout, &format!("maiyulao-cad {args:?}"))
}

/// 先断言键存在，再取出对象值
fn object<'a>(map: &'a Map<String, Value>, key: &str) -> &'a Map<String, Value> {
    assert!(map.contains_key(key), "missing {key}");
    map[key]
        .as_object()
        .unwrap_or_else(|| panic!("{key} is not an object"))
}

fn keys(map: &Map<String, Value>) -> Vec<&str> {
    map.keys().map(String::as_str).collect()
}

/// Cargo.lock 中的一个 [[package]]
#[derive(Default)]
struct LockedPackage {
    name: String,
    version: String,
    source: String,
    dependencies: Vec<String>,
}

/// 逐行扫描 Cargo.lock：[[package]] 开始一个包，其他表头结束当前包；读取 name、version、source 与
/// dependencies 数组的条目（去掉引号与尾逗号）
fn locked_packages() -> Vec<LockedPackage> {
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock");
    let text = std::fs::read_to_string(&lock).expect("read Cargo.lock");
    let mut packages = Vec::new();
    let mut current: Option<LockedPackage> = None;
    let mut in_dependencies = false;
    for line in text.lines().map(str::trim) {
        if in_dependencies {
            if line == "]" {
                in_dependencies = false;
            } else if let Some(pkg) = current.as_mut() {
                pkg.dependencies.push(line.trim_end_matches(',').trim_matches('"').to_owned());
            }
            continue;
        }
        if line.starts_with('[') {
            packages.extend(current.take());
            if line == "[[package]]" {
                current = Some(LockedPackage::default());
            }
            continue;
        }
        let (Some(pkg), Some((key, value))) = (current.as_mut(), line.split_once(" = ")) else {
            continue;
        };
        let value = value.trim_matches('"').to_owned();
        match key {
            "name" => pkg.name = value,
            "version" => pkg.version = value,
            "source" => pkg.source = value,
            "dependencies" => in_dependencies = value == "[",
            _ => {}
        }
    }
    packages.extend(current);
    packages
}

/// 根包（maiyulao-cad 当前版本）依赖条目写成 "<name> <version>" 时取该版本；裸名称条目或根包不直接依赖
/// （如 fontdue）时要求锁文件中同名包唯一
fn locked<'a>(packages: &'a [LockedPackage], name: &str) -> &'a LockedPackage {
    let pinned_in = |pkg: &'a LockedPackage| -> Option<&'a str> {
        pkg.dependencies
            .iter()
            .find_map(|dep| dep.strip_prefix(name)?.strip_prefix(' '))
            .map(|rest| rest.split(' ').next().unwrap_or(rest))
    };
    let root = packages
        .iter()
        .find(|p| p.name == env!("CARGO_PKG_NAME") && p.version == env!("CARGO_PKG_VERSION"))
        .expect("Cargo.lock has the root package");
    let pinned = pinned_in(root).or_else(|| {
        let mut versions = packages
            .iter()
            .filter(|p| p.source.is_empty())
            .filter_map(pinned_in);
        let first = versions.next()?;
        versions.all(|v| v == first).then_some(first)
    });
    let candidates: Vec<&LockedPackage> = packages
        .iter()
        .filter(|p| p.name == name && pinned.is_none_or(|v| p.version == v))
        .collect();
    assert_eq!(candidates.len(), 1, "Cargo.lock has no unique {name} (pinned {pinned:?})");
    candidates[0]
}

/// 测试独立从 Cargo.lock 推导的完整版本号与解析器的 git 提交哈希
struct LockVersions {
    acadrust: String,
    acadrust_git_rev: String,
    tiny_skia: String,
    ttf_parser: String,
    krilla: String,
    i_overlay: String,
    rstar: String,
    fontdue: String,
}

fn lock_versions() -> LockVersions {
    let packages = locked_packages();
    let version = |name: &str| locked(&packages, name).version.clone();
    let acadrust = locked(&packages, "acadrust");
    let (_, rev) = acadrust
        .source
        .split_once('#')
        .unwrap_or_else(|| panic!("acadrust source has no '#<commit>': {}", acadrust.source));
    LockVersions {
        acadrust: acadrust.version.clone(),
        acadrust_git_rev: rev.to_owned(),
        tiny_skia: version("tiny-skia"),
        ttf_parser: version("ttf-parser"),
        krilla: version("krilla"),
        i_overlay: version("i_overlay"),
        rstar: version("rstar"),
        fontdue: version("fontdue"),
    }
}

/// v11.3.1 的精度规则：只保留前两段（"0.12.0" -> "0.12"）
fn major_minor(version: &str) -> String {
    version.split('.').take(2).collect::<Vec<_>>().join(".")
}

/// engines 的键序为 ENGINE_KEYS；5 个既有串按 v11.3.1 的格式与精度由锁文件版本拼出，parser_git_rev 等于锁文件中
/// 解析器 git 源 '#' 之后的 40 位提交哈希，font_raster 为 `fontdue <锁文件版本> (via acadrust)`；
/// version == "<包版本>-pure-rust-acadrust-<锁文件版本>" == CORE_VERSION；输出不含 unknown
#[test]
fn doctor_engine_versions_match_cargo_lock() {
    let tmp = hermetic_tempdir();
    let out = run(tmp.path(), &["doctor", "--json"], &[]);
    let stdout = String::from_utf8(out.stdout).expect("utf-8 stdout");
    assert!(!stdout.contains("unknown"), "doctor --json reports an unknown version: {stdout}");
    let doctor = parse_object(stdout.as_bytes(), "doctor --json");
    let lock = lock_versions();

    let expected_version = format!("{}-pure-rust-acadrust-{}", env!("CARGO_PKG_VERSION"), lock.acadrust);
    assert_eq!(expected_version, _rust_core::CORE_VERSION);
    assert!(doctor.contains_key("version"));
    assert_eq!(doctor["version"], Value::String(expected_version));

    let rev = &lock.acadrust_git_rev;
    assert!(
        rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
        "Cargo.lock acadrust source does not end with a full commit hash: {rev}"
    );
    let engines = object(&doctor, "engines");
    assert_eq!(keys(engines), ENGINE_KEYS);
    let expected = [
        ("parser", format!("acadrust {}", lock.acadrust)),
        (
            "rasterizer",
            format!(
                "tiny-skia {} + ttf-parser {}",
                major_minor(&lock.tiny_skia),
                major_minor(&lock.ttf_parser)
            ),
        ),
        ("vector_pdf", format!("krilla {} (CJK subsetting + ToUnicode)", major_minor(&lock.krilla))),
        (
            "topology",
            format!("i_overlay {} + geo-polygonize-core + planar half-edge", lock.i_overlay),
        ),
        ("spatial_index", format!("rstar {}", major_minor(&lock.rstar))),
        ("parser_git_rev", rev.clone()),
        ("font_raster", format!("fontdue {} (via acadrust)", lock.fontdue)),
    ];
    for (key, value) in expected {
        assert_eq!(engines.get(key), Some(&Value::String(value)), "engines.{key}");
    }
}

/// 未设置任何 CADPEEK_* / MAIYULAO_* 变量时：identity_fastpath 为 false，xref_policy 为 strict_dir，
/// cache_budgets 依次为 192 / 128 / 2048 MiB（有效工作集不超过 2048）、XREF 场景复用开、measure 磁盘缓存关，
/// mcp 为三个协议版本、默认 2024-11-05、6 / 64 MiB、structured 开，ablation 为词表未消融、内容校验仅在非 unix 开
#[test]
fn doctor_reports_default_runtime_fields() {
    let tmp = hermetic_tempdir();
    let doctor = run_json(tmp.path(), &["doctor", "--json"], &[]);
    assert!(doctor.contains_key("identity_fastpath"));
    assert_eq!(doctor["identity_fastpath"], Value::Bool(false));
    assert!(doctor.contains_key("xref_policy"));
    assert_eq!(doctor["xref_policy"], "strict_dir");

    let budgets = object(&doctor, "cache_budgets");
    assert_eq!(
        keys(budgets),
        [
            "doc_cache_mb",
            "scene_cache_mb",
            "working_set_mb",
            "working_set_effective_mb",
            "xref_scene_cache",
            "measure_disk_cache",
        ]
    );
    assert_eq!(budgets["doc_cache_mb"], 192);
    assert_eq!(budgets["scene_cache_mb"], 128);
    assert_eq!(budgets["working_set_mb"], 2048);
    let effective = budgets["working_set_effective_mb"].as_u64();
    assert!(effective.is_some_and(|mb| mb <= 2048), "working_set_effective_mb: {effective:?}");
    assert_eq!(budgets["xref_scene_cache"], Value::Bool(true));
    assert_eq!(budgets["measure_disk_cache"], Value::Bool(false));

    // 紧凑序列化逐字节比较，同时检查键序与取值
    assert!(doctor.contains_key("mcp"));
    assert_eq!(
        doctor["mcp"].to_string(),
        r#"{"protocol_versions":["2024-11-05","2025-06-18","2025-11-25"],"default_protocol":"2024-11-05","result_limit_mb":6,"output_limit_mb":64,"structured":true}"#
    );
    assert!(doctor.contains_key("ablation"));
    assert_eq!(
        doctor["ablation"].to_string(),
        format!(r#"{{"domain_lexicons_disabled":false,"verify_content":{}}}"#, !cfg!(unix))
    );
}

/// 生产路径读取的环境变量都反映到 doctor：缓存预算取覆盖值，CADPEEK_XREF_CACHE=0 同时关闭 XREF 场景复用与
/// measure 磁盘缓存，单条结果上限取 min(RESULT, OUTPUT, 32 MiB)，CADPEEK_MCP_STRUCTURED=0 关闭 structured，
/// 消融与内容校验开关为 true，CADPEEK_XREF_SANDBOX=disabled 报 disabled；--allow-external-xrefs 报 allow_local；
/// CADPEEK_MCP_OUTPUT_MB=1 时两个上限都是 1 MiB
#[test]
fn doctor_reflects_environment_overrides() {
    let tmp = hermetic_tempdir();
    let measure_dir = tmp.path().join("mc");
    let doctor = run_json(
        tmp.path(),
        &["doctor", "--json"],
        &[
            ("CADPEEK_DOC_CACHE_MB", "64"),
            ("CADPEEK_SCENE_CACHE_MB", "32"),
            ("CADPEEK_WORKING_SET_MB", "256"),
            ("CADPEEK_XREF_CACHE", "0"),
            ("CADPEEK_MEASURE_CACHE_DIR", path_str(&measure_dir)),
            ("CADPEEK_MCP_RESULT_MB", "64"),
            ("CADPEEK_MCP_STRUCTURED", "0"),
            ("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1"),
            ("CADPEEK_VERIFY_CONTENT", "1"),
            ("CADPEEK_XREF_SANDBOX", "disabled"),
        ],
    );
    let budgets = object(&doctor, "cache_budgets");
    for (key, mb) in [("doc_cache_mb", 64), ("scene_cache_mb", 32), ("working_set_mb", 256)] {
        assert!(budgets.contains_key(key), "missing cache_budgets.{key}");
        assert_eq!(budgets[key], mb, "cache_budgets.{key}");
    }
    assert!(budgets.contains_key("working_set_effective_mb"));
    let effective = budgets["working_set_effective_mb"].as_u64();
    assert!(effective.is_some_and(|mb| mb <= 256), "working_set_effective_mb: {effective:?}");
    for key in ["xref_scene_cache", "measure_disk_cache"] {
        assert!(budgets.contains_key(key), "missing cache_budgets.{key}");
        assert_eq!(budgets[key], Value::Bool(false), "cache_budgets.{key}");
    }
    let mcp = object(&doctor, "mcp");
    for (key, value) in [
        ("default_protocol", Value::from("2024-11-05")),
        ("result_limit_mb", Value::from(32)),
        ("output_limit_mb", Value::from(64)),
        ("structured", Value::Bool(false)),
    ] {
        assert_eq!(mcp.get(key), Some(&value), "mcp.{key}");
    }
    let ablation = object(&doctor, "ablation");
    for key in ["domain_lexicons_disabled", "verify_content"] {
        assert_eq!(ablation.get(key), Some(&Value::Bool(true)), "ablation.{key}");
    }
    assert!(doctor.contains_key("xref_policy"));
    assert_eq!(doctor["xref_policy"], "disabled");

    let allowed = run_json(tmp.path(), &["--allow-external-xrefs", "doctor", "--json"], &[]);
    assert!(allowed.contains_key("xref_policy"));
    assert_eq!(allowed["xref_policy"], "allow_local");

    let narrow = run_json(tmp.path(), &["doctor", "--json"], &[("CADPEEK_MCP_OUTPUT_MB", "1")]);
    let mcp = object(&narrow, "mcp");
    assert_eq!(mcp.get("result_limit_mb"), Some(&Value::from(1)));
    assert_eq!(mcp.get("output_limit_mb"), Some(&Value::from(1)));
}

/// 0 值报生效值：CADPEEK_MCP_RESULT_MB=0 视为未设置，单条结果上限报默认 6 MiB、在途容量仍为 64 MiB；
/// CADPEEK_MCP_OUTPUT_MB=0 时在途容量为 0，单条结果上限随之为 0
#[test]
fn doctor_reports_effective_zero_limits() {
    let tmp = hermetic_tempdir();
    for (var, result_mb, output_mb) in [("CADPEEK_MCP_RESULT_MB", 6, 64), ("CADPEEK_MCP_OUTPUT_MB", 0, 0)] {
        let doctor = run_json(tmp.path(), &["doctor", "--json"], &[(var, "0")]);
        let mcp = object(&doctor, "mcp");
        for (key, mb) in [("result_limit_mb", result_mb), ("output_limit_mb", output_mb)] {
            assert!(mcp.contains_key(key), "{var}=0: missing mcp.{key}");
            assert_eq!(mcp[key], mb, "{var}=0: mcp.{key}");
        }
    }
}

/// CADPEEK_XREF_ROOT 与 CADPEEK_MEASURE_CACHE_DIR 指向临时目录下尚不存在的目录时：JSON 报 strict_dir 与
/// measure_disk_cache true，文本报 `XREF policy : strict_dir` 与 measure disk cache on；两种输出的 stdout 与
/// stderr 都不含临时目录路径，两个目录都没有被创建
#[test]
fn doctor_never_prints_configured_paths() {
    let tmp = hermetic_tempdir();
    let xref_root = tmp.path().join("xr");
    let measure_dir = tmp.path().join("mc");
    let env = [
        ("CADPEEK_XREF_ROOT", path_str(&xref_root)),
        ("CADPEEK_MEASURE_CACHE_DIR", path_str(&measure_dir)),
    ];
    let json_out = run(tmp.path(), &["doctor", "--json"], &env);
    let text_out = run(tmp.path(), &["doctor"], &env);
    for (label, out) in [("doctor --json", &json_out), ("doctor", &text_out)] {
        for (stream, bytes) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
            let printed = String::from_utf8_lossy(bytes);
            let masked = mask(&printed, tmp.path());
            assert!(printed == masked, "{label} {stream} prints a configured path: {masked}");
        }
    }

    let doctor = parse_object(&json_out.stdout, "doctor --json");
    assert!(doctor.contains_key("xref_policy"));
    assert_eq!(doctor["xref_policy"], "strict_dir");
    let budgets = object(&doctor, "cache_budgets");
    assert_eq!(budgets.get("measure_disk_cache"), Some(&Value::Bool(true)));
    let text = String::from_utf8(text_out.stdout).expect("utf-8 stdout");
    assert!(text.lines().any(|l| l == "XREF policy : strict_dir"), "text output: {text}");
    assert!(
        text.lines().any(|l| l.starts_with("Caches      : ") && l.ends_with(", measure disk cache on")),
        "text output: {text}"
    );
    assert!(!xref_root.exists(), "doctor created the CADPEEK_XREF_ROOT directory");
    assert!(!measure_dir.exists(), "doctor created the CADPEEK_MEASURE_CACHE_DIR directory");
}

/// `schema doctor --json` 的 json_output_keys 与 doctor --json 的顶层键序逐项相等，且都等于 DOCTOR_KEYS
#[test]
fn doctor_json_output_keys_match_payload() {
    let tmp = hermetic_tempdir();
    let doctor = run_json(tmp.path(), &["doctor", "--json"], &[]);
    assert_eq!(keys(&doctor), DOCTOR_KEYS);
    let schema = run_json(tmp.path(), &["schema", "doctor", "--json"], &[]);
    assert!(schema.contains_key("json_output_keys"), "schema doctor --json has no json_output_keys");
    let listed: Vec<&str> = schema["json_output_keys"]
        .as_array()
        .expect("json_output_keys is an array")
        .iter()
        .map(|k| k.as_str().expect("json_output_keys entries are strings"))
        .collect();
    assert_eq!(listed, keys(&doctor));
}

/// 文本输出逐行带 TEXT_LABELS 标签：首行为 `cadpeek-rs <CORE_VERSION>`；Parser 行为锁文件中的完整版本；
/// Rasterizer、Vector PDF、Topology 三行按 v11.3.1 的文字与精度由锁文件版本拼出（当前锁文件下与 v11.3.1
/// 逐字相同）；其后的 Font raster、XREF policy、MCP、Caches、Identity、Ablation 行报告默认配置
#[test]
fn doctor_text_output_uses_derived_versions() {
    let tmp = hermetic_tempdir();
    let out = run(tmp.path(), &["doctor"], &[]);
    let text = String::from_utf8(out.stdout).expect("utf-8 stdout");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), TEXT_LABELS.len(), "text output: {text}");
    for (line, label) in lines.iter().zip(TEXT_LABELS) {
        assert!(line.starts_with(label), "expected a {label:?} line, got {line:?}");
    }
    let lock = lock_versions();
    let expected = [
        (0, format!("cadpeek-rs {}", _rust_core::CORE_VERSION)),
        (3, format!("Parser      : acadrust {} (native binary DWG AC1009..AC1032 + DXF)", lock.acadrust)),
        (
            4,
            format!(
                "Rasterizer  : tiny-skia {} + ttf-parser {} (PaperSpace VIEWPORT + CTB + Grid)",
                major_minor(&lock.tiny_skia),
                major_minor(&lock.ttf_parser)
            ),
        ),
        (
            5,
            format!(
                "Vector PDF  : krilla {} (multi-page + CJK font subsetting + searchable text)",
                major_minor(&lock.krilla)
            ),
        ),
        (
            6,
            format!(
                "Topology    : i_overlay {} + rstar {} (unbounded segment stitching)",
                major_minor(&lock.i_overlay),
                major_minor(&lock.rstar)
            ),
        ),
        (7, format!("Font raster : fontdue {} (via acadrust)", lock.fontdue)),
        (8, "XREF policy : strict_dir".to_owned()),
        (
            9,
            "MCP         : protocols 2024-11-05, 2025-06-18, 2025-11-25 (default 2024-11-05), \
             result limit 6 MiB, output limit 64 MiB, structured on"
                .to_owned(),
        ),
        (11, "Identity    : fast path off".to_owned()),
        (
            12,
            format!(
                "Ablation    : domain lexicons enabled, verify content {}",
                if cfg!(unix) { "off" } else { "on" }
            ),
        ),
    ];
    for (index, line) in expected {
        assert_eq!(lines[index], line, "line {index}");
    }
    let caches = lines[10];
    assert!(
        caches.starts_with("Caches      : doc 192 MiB, scene 128 MiB, working set 2048 MiB (effective ")
            && caches.ends_with(" MiB), XREF scene reuse on, measure disk cache off"),
        "line 10: {caches}"
    );
}
