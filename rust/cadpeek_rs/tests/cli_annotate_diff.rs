#![cfg(feature = "cli")]
//! annotate 换行注入被转义、UCS 旋转图纸 inspect→annotate 坐标往返、diff 拆分/合并仅为表示差异
//! —— CLI 黑盒测试
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run_json(args: &[&str]) -> Value {
    let out = hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad");
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

/// 最小 HEADER：只声明 $INSUNITS = 4（毫米）
const PLAIN_HEADER: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n";
/// TABLES（仅图层 0）+ ENTITIES 段开头
const DXF_BODY_HEAD: &str = "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n\
0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

/// 合成 ASCII DXF 写入 TempDir（输入、输出都只落在 TempDir）
fn write_dxf(dir: &Path, name: &str, header: &str, entities: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("{header}{DXF_BODY_HEAD}{entities}{DXF_TAIL}"))
        .unwrap_or_else(|e| panic!("write {name}: {e}"));
    p
}

/// 图层 0 上的 LINE，坐标以 {:?} 全精度写出
fn line_ent(a: (f64, f64), b: (f64, f64)) -> String {
    format!(
        "0\nLINE\n8\n0\n10\n{:?}\n20\n{:?}\n11\n{:?}\n21\n{:?}\n",
        a.0, a.1, b.0, b.1
    )
}

/// DXF 原文按行 trim 后两两配对为 (组码, 值)：与任何 DXF 读取器无关
fn dxf_pairs(text: &str) -> Vec<(&str, &str)> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    lines.chunks_exact(2).map(|c| (c[0], c[1])).collect()
}

fn count_pair(pairs: &[(&str, &str)], code: &str, value: &str) -> usize {
    pairs
        .iter()
        .filter(|&&(c, v)| c == code && v == value)
        .count()
}

fn num(v: &Value, key: &str) -> f64 {
    v[key]
        .as_f64()
        .unwrap_or_else(|| panic!("`{key}` missing or not a number: {v}"))
}

fn entities(q: &Value) -> &[Value] {
    q["entities"]
        .as_array()
        .unwrap_or_else(|| panic!("query.entities missing: {q}"))
}

/// [x0, y0, x1, y1] JSON 数组 → f64
fn bbox4(v: &Value) -> [f64; 4] {
    let a = v
        .as_array()
        .unwrap_or_else(|| panic!("bbox is not a JSON array: {v}"));
    assert_eq!(a.len(), 4, "bbox must have 4 components: {v}");
    [0, 1, 2, 3].map(|i| {
        a[i].as_f64()
            .unwrap_or_else(|| panic!("bbox[{i}] not a number: {v}"))
    })
}

fn bbox_center(b: [f64; 4]) -> (f64, f64) {
    ((b[0] + b[2]) / 2.0, (b[1] + b[3]) / 2.0)
}

fn dist(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// 绕原点逆时针旋转 deg 度：(x cos − y sin, x sin + y cos)
fn rot(deg: f64, (x, y): (f64, f64)) -> (f64, f64) {
    let (s, c) = deg.to_radians().sin_cos();
    (x * c - y * s, x * s + y * c)
}

// 换行注入载荷：若换行未被转义，TEXT 值会被 DXF 读取器解析出一条 (0,0)-(9999,9999) 的 LINE 和一个 CIRCLE
// （值行之后恰好偶数行，组码/值配对不错位）；图层名载荷则会在每个组码 8 之后多出一条 (0, LINE)。
const INJECT_MSG: &str = "inj\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n9999\n21\n9999\n\
0\nCIRCLE\n8\n0\n10\n5\n20\n5\n40\n1";
const INJECT_LAYER: &str = "AI\n0\nLINE\n8\n0";
/// 合法的批注图层名：--note 注入用例用它，确保只考察消息里的换行
const NOTE_LAYER: &str = "AI_INJECT";
/// 注入几何的坐标：任何实体 bbox 触及该值即说明载荷被当作几何解析
const INJECT_COORD: f64 = 9999.0;

/// annotate 的 --note 消息与 --layer 图层名中的换行不得产生 DXF 组码注入 ——
/// 消息里的换行被转义：输出 DXF 原文只多出修订云 + 引线 + 文字 3 个实体，query 读回的语义计数一致，且无注入几何；
/// 图层名里的换行（控制字符，`audit --spec` 会拒收）在写任何东西之前以 INVALID_ARGS 拒绝（#1730），不产出文件。
#[test]
fn annotate_newline_injection_escaped() {
    let tmp = hermetic_tempdir();
    let lines: String = (0_i32..5)
        .map(|i| {
            let x = 100.0 * f64::from(i);
            line_ent((x, 0.0), (x + 80.0, 60.0))
        })
        .collect();
    let src = write_dxf(tmp.path(), "src.dxf", PLAIN_HEADER, &lines);
    let out = tmp.path().join("out.dxf");
    let note = format!("200,30,{INJECT_MSG}");

    // 图层名载荷：拒绝（退出码 2 / INVALID_ARGS），且不写出任何文件
    let refused = hermetic_cmd()
        .args([
            "annotate",
            path_str(&src),
            "-o",
            path_str(&out),
            "--note",
            note.as_str(),
            "--layer",
            INJECT_LAYER,
            "--json",
        ])
        .output()
        .expect("spawn maiyulao-cad");
    let refused_err = String::from_utf8_lossy(&refused.stderr);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "annotate with a newline in --layer must be refused: {refused_err}"
    );
    assert!(
        refused_err.contains("INVALID_ARGS") && refused_err.contains("invalid review layer name"),
        "refusal must name the layer argument: {refused_err}"
    );
    assert!(!out.exists(), "a refused annotate must not write {out:?}");

    let ann = run_json(&[
        "annotate",
        path_str(&src),
        "-o",
        path_str(&out),
        "--note",
        &note,
        "--layer",
        NOTE_LAYER,
        "--json",
    ]);
    assert_eq!(ann["layer"].as_str(), Some(NOTE_LAYER), "annotate layer: {ann}");
    assert_eq!(
        ann["annotations_added"].as_u64(),
        Some(1),
        "annotate annotations_added: {ann}"
    );

    // 原始组码对：5 条源 LINE + 1 条引线、1 个修订云、1 个文字；注入的 LINE / CIRCLE 不得出现
    let text = std::fs::read_to_string(&out).expect("read annotated dxf");
    let pairs = dxf_pairs(&text);
    assert_eq!(count_pair(&pairs, "0", "LINE"), 6, "(0, LINE) pairs in annotated dxf");
    assert_eq!(
        count_pair(&pairs, "0", "LWPOLYLINE"),
        1,
        "(0, LWPOLYLINE) pairs in annotated dxf"
    );
    assert_eq!(count_pair(&pairs, "0", "TEXT"), 1, "(0, TEXT) pairs in annotated dxf");
    assert_eq!(count_pair(&pairs, "0", "CIRCLE"), 0, "(0, CIRCLE) pairs in annotated dxf");

    // 语义读回：只多出 3 个批注实体，共处同一个含 "AI" 的图层
    let q = run_json(&["query", path_str(&out), "--limit", "0", "--json"]);
    assert_eq!(q["total"].as_u64(), Some(8), "annotated dxf query total");
    let ents = entities(&q);
    let notes: Vec<&Value> = ents
        .iter()
        .filter(|e| e["layer"].as_str() != Some("0"))
        .collect();
    assert_eq!(notes.len(), 3, "entities off layer 0: {notes:?}");
    let layer = notes[0]["layer"]
        .as_str()
        .expect("annotation layer is a string");
    assert_eq!(layer, NOTE_LAYER, "annotation layer");
    assert!(
        notes.iter().all(|e| e["layer"].as_str() == Some(layer)),
        "annotations split across layers: {notes:?}"
    );
    let mut kinds: Vec<&str> = notes
        .iter()
        .map(|e| e["etype"].as_str().expect("query etype"))
        .collect();
    kinds.sort_unstable();
    assert_eq!(kinds, ["LINE", "LWPOLYLINE", "TEXT"], "annotation entity types");
    let label = notes
        .iter()
        .find(|e| e["etype"] == "TEXT")
        .and_then(|e| e["text"].as_str())
        .expect("annotation TEXT value");
    assert!(
        !label.contains(['\n', '\r']),
        "TEXT value still carries a line break: {label:?}"
    );
    assert!(
        label.starts_with("inj"),
        "TEXT value lost the message head: {label:?}"
    );
    for e in ents {
        let b = bbox4(&e["bbox"]);
        assert!(
            b[2] < INJECT_COORD && b[3] < INJECT_COORD,
            "injected geometry reached {b:?}: {e}"
        );
    }
}

/// UCS 往返用例：$UCSXDIR 与全部 TEXT 旋转同为 30°
const UCS_DEG: f64 = 30.0;
/// TARGET-A 的原始 WCS 插入点
const TARGET_A: (f64, f64) = (1000.0, 500.0);

/// 模型空间 UCS 旋转 UCS_DEG 的 HEADER（cos/sin 以 {:?} 全精度写出）
fn ucs_header() -> String {
    let (s, c) = UCS_DEG.to_radians().sin_cos();
    format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n\
9\n$UCSORG\n10\n0.0\n20\n0.0\n30\n0.0\n\
9\n$UCSXDIR\n10\n{c:?}\n20\n{s:?}\n30\n0.0\n\
9\n$UCSYDIR\n10\n{:?}\n20\n{c:?}\n30\n0.0\n0\nENDSEC\n",
        -s
    )
}

/// 4 个 UCS_DEG 旋转的 TEXT（默认对齐）+ 4 条 LINE 围成 R(UCS_DEG)·[(600,−400)..(1900,700)] 矩形；
/// 无 bulge / ARC / INSERT（已知缺陷：UCS 旋转路径下多段线忽略 bulge、ARC 只取 9 个采样点，bbox 偏小）
fn ucs_entities() -> String {
    let texts = [
        (TARGET_A, "TARGET-A"),
        ((1200.0, 800.0), "ROOM-B"),
        ((1500.0, 650.0), "ROOM-C"),
        ((900.0, 1100.0), "ROOM-D"),
    ];
    let mut ents: String = texts
        .iter()
        .map(|&((x, y), label)| {
            format!("0\nTEXT\n8\n0\n10\n{x:.1}\n20\n{y:.1}\n40\n25.0\n50\n{UCS_DEG:.1}\n1\n{label}\n")
        })
        .collect();
    let corners = [(600.0, -400.0), (1900.0, -400.0), (1900.0, 700.0), (600.0, 700.0)]
        .map(|p| rot(UCS_DEG, p));
    for i in 0..4 {
        ents.push_str(&line_ent(corners[i], corners[(i + 1) % 4]));
    }
    ents
}

/// inspect.texts 中指定文字的 (x, y)
fn text_xy(ins: &Value, label: &str) -> (f64, f64) {
    let texts = ins["inspect"]["texts"]
        .as_array()
        .unwrap_or_else(|| panic!("inspect.texts missing: {ins}"));
    let t = texts
        .iter()
        .find(|t| t["text"] == label)
        .unwrap_or_else(|| panic!("{label} not in inspect.texts: {texts:?}"));
    (num(t, "x"), num(t, "y"))
}

/// 批注输出中唯一修订云（AI_REVIEW_NOTES 层 LWPOLYLINE）的 bbox 中心。
/// 修订云自带 bulge，而 UCS 旋转路径忽略 bulge（已知缺陷），故用 --no-rotate 在原始 WCS 读取；
/// 对称 8 瓣云的 bbox 中心即云心。
fn cloud_center(out: &Path) -> (f64, f64) {
    let q = run_json(&[
        "query",
        path_str(out),
        "--layer",
        "AI_REVIEW_NOTES",
        "--type",
        "LWPOLYLINE",
        "--no-rotate",
        "--limit",
        "0",
        "--json",
    ]);
    assert_eq!(q["total"].as_u64(), Some(1), "revcloud count: {q}");
    bbox_center(bbox4(&entities(&q)[0]["bbox"]))
}

/// $UCSXDIR = 30° 的模型空间图，取 inspect（自动 UCS 归正）坐标作 --note，
/// annotate 会替换已有的输出文件，因此输出名必须是图纸：写成备注文件或漏写扩展名时拒绝，原文件不变
#[test]
fn annotate_refuses_an_output_that_is_not_a_drawing() {
    let tmp = hermetic_tempdir();
    let input = write_dxf(tmp.path(), "plan.dxf", PLAIN_HEADER, &line_ent((0.0, 0.0), (100.0, 50.0)));
    let notes = tmp.path().join("notes.json");
    let notes_text = r#"[{"x": 50, "y": 25, "message": "CHECK"}]"#;
    std::fs::write(&notes, notes_text).unwrap();
    let bare = tmp.path().join("reviewed");
    let annotate = |out: &Path, extra: &[&str]| {
        let args = ["annotate", path_str(&input), "--notes-json", path_str(&notes), "-o", path_str(out)];
        hermetic_cmd().args(args).args(extra).output().expect("spawn maiyulao-cad")
    };

    for out in [&notes, &bare] {
        for extra in [&["--json"][..], &["--json", "--overlay"]] {
            let res = annotate(out, extra);
            let said = [res.stdout, res.stderr].concat();
            let said = String::from_utf8_lossy(&said);
            assert!(!res.status.success(), "{} was accepted: {said}", out.display());
            assert!(said.contains("specify a .dxf or .dwg output"), "{said}");
        }
    }
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), notes_text);
    assert!(!bare.exists());

    let upper = tmp.path().join("REVIEWED.DXF");
    let res = annotate(&upper, &["--json"]);
    assert!(res.status.success(), "{}", String::from_utf8_lossy(&res.stderr));
    assert!(upper.exists());
}

/// A DXF names linetypes in any letter case and gives a second alignment point to texts that do not
/// use it. Neither is kept by a DWG, and neither changes the drawing: it can be reviewed and saved
/// as a DWG.
#[test]
fn dxf_drawings_are_annotated_and_saved_as_dwg() {
    let bench = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/takeoff_bench");
    for name in ["01_dimlfac10_unitless.dxf", "05_axes_seam_and_schedule.dxf"] {
        let tmp = hermetic_tempdir();
        let dir = tmp.path();
        let text = std::fs::read_to_string(bench.join(name)).expect(name);
        let layers = text.replace("  6\nContinuous\n", "  6\nCONTINUOUS\n");
        assert_ne!(layers, text, "{name} has no layer with a linetype");
        let [src, noted, saved] = ["in.dxf", "noted.dwg", "saved.dwg"].map(|f| dir.join(f));
        std::fs::write(&src, layers).unwrap();

        let note = ["annotate", path_str(&src), "-o", path_str(&noted), "--note", "0,0,CHECK"];
        let out = run_json(&[&note[..], &["--json"]].concat());
        assert_eq!(out["write_warnings"], json!([]), "{name}: {out}");
        assert_eq!(out["degraded"], json!(false), "{name}: {out}");

        let code = "return cad.open('in.dxf').saveAs('saved.dwg').ok;";
        let out = run_json(&["eval", "--code", code, "--workspace", path_str(dir), "--json"]);
        assert_eq!(out["result"], json!(true), "{name}: {out}");
        let diff = run_json(&["diff", path_str(&src), path_str(&saved), "--json"]);
        assert_eq!(diff["total_changes"], json!(0), "{name}: {diff}");
    }
}

/// annotate 的逆旋转把修订云中心还原到原 WCS 插入点；--no-rotate 对照证明逆旋转来自 UCS 分支
#[test]
fn annotate_inverts_ucs_rotation_roundtrip() {
    let tmp = hermetic_tempdir();
    let src = write_dxf(tmp.path(), "ucs.dxf", &ucs_header(), &ucs_entities());
    let f = path_str(&src);

    let ins = run_json(&["inspect", f, "--json"]);
    let ucs = num(&ins["inspect"], "ucs_deg");
    assert!(
        (ucs - UCS_DEG).abs() <= 1e-9,
        "inspect.ucs_deg {ucs} != {UCS_DEG}"
    );
    let b = &ins["inspect"]["bbox"];
    let span = num(b, "width").max(num(b, "height"));
    let tol = 1e-9 * span;
    let (xi, yi) = text_xy(&ins, "TARGET-A");

    let note = format!("{xi},{yi},CHECK-A");
    let out = tmp.path().join("out.dxf");
    let ann = run_json(&["annotate", f, "-o", path_str(&out), "--note", &note, "--json"]);
    assert_eq!(
        ann["annotations_added"].as_u64(),
        Some(1),
        "annotate annotations_added: {ann}"
    );
    let c = cloud_center(&out);
    // 实现精确性：云心 == R(+UCS_DEG)·(xi, yi)
    let exp = rot(UCS_DEG, (xi, yi));
    let d = dist(c, exp);
    assert!(
        d <= tol,
        "revcloud center {c:?} not inverse-rotated: expected {exp:?} = R(+{UCS_DEG}°)·({xi}, {yi}), \
         |d| = {d:e} > {tol:e}"
    );
    // 端到端：inspect 的 x/y 以 2 位小数序列化（每轴误差 ≤ 0.005），旋转保距，
    // 还原到原 WCS 的误差上界为 √2 × 0.005（序列化精度界，不是几何容差）
    let bound = 2f64.sqrt() * 0.005 + tol;
    let d0 = dist(c, TARGET_A);
    assert!(
        d0 <= bound,
        "revcloud center {c:?} vs original WCS insertion {TARGET_A:?}: |d| = {d0:e} > {bound:e}"
    );

    // 对照 1：--no-rotate 时 inspect 直接报告原始 WCS 插入点
    let raw = run_json(&["inspect", f, "--no-rotate", "--json"]);
    let p = text_xy(&raw, "TARGET-A");
    let dp = dist(p, TARGET_A);
    assert!(
        dp <= tol,
        "inspect --no-rotate TARGET-A {p:?} vs {TARGET_A:?}: |d| = {dp:e} > {tol:e}"
    );

    // 对照 2：annotate --no-rotate 不做逆旋转，云心即 note 坐标
    let out_raw = tmp.path().join("out_no_rotate.dxf");
    run_json(&[
        "annotate",
        f,
        "-o",
        path_str(&out_raw),
        "--note",
        &note,
        "--no-rotate",
        "--json",
    ]);
    let cr = cloud_center(&out_raw);
    let dn = dist(cr, (xi, yi));
    assert!(
        dn <= tol,
        "annotate --no-rotate revcloud center {cr:?} vs note ({xi}, {yi}): |d| = {dn:e} > {tol:e}"
    );
}

/// diff 用例的矩形 [x0, y0, x1, y1]（6000 × 4000，远离原点）
const RECT: [f64; 4] = [1000.0, 2000.0, 7000.0, 6000.0];
const CIRCLE: &str = "0\nCIRCLE\n8\n0\n10\n4000.0\n20\n4000.0\n40\n500.0\n";

/// 闭合 LWPOLYLINE（70=1）四顶点
fn rect_lwpoly([x0, y0, x1, y1]: [f64; 4]) -> String {
    format!(
        "0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n\
10\n{x0:?}\n20\n{y0:?}\n10\n{x1:?}\n20\n{y0:?}\n10\n{x1:?}\n20\n{y1:?}\n10\n{x0:?}\n20\n{y1:?}\n"
    )
}

/// 同一矩形炸开为 4 条首尾相接的 LINE；top_shift 只平移上边（两端 y 同加）
fn rect_lines([x0, y0, x1, y1]: [f64; 4], top_shift: f64) -> String {
    let yt = y1 + top_shift;
    [
        line_ent((x0, y0), (x1, y0)),
        line_ent((x1, y0), (x1, y1)),
        line_ent((x1, yt), (x0, yt)),
        line_ent((x0, y1), (x0, y0)),
    ]
    .concat()
}

/// 不传 --auto-align（已知缺陷：其阈值为绝对世界单位，结果随单位缩放而变）、--tol、-o（输入保护：
/// 写文件的命令不检查输出路径是否就是输入文件）
fn diff_json(a: &Path, b: &Path) -> Value {
    run_json(&["diff", path_str(a), path_str(b), "--json"])
}

fn representation_only(v: &Value) -> &[Value] {
    v["representation_only_changes"]
        .as_array()
        .unwrap_or_else(|| panic!("representation_only_changes missing: {v}"))
}

fn auto_diff(a: &Path, b: &Path) -> Value {
    run_json(&["diff", path_str(a), path_str(b), "--auto-align", "--json"])
}

fn alignment_grid(dx: f64) -> String {
    let mut body = String::new();
    for i in 0..=4 {
        let x = dx + 300. * f64::from(i);
        body.push_str(&line_ent((x, 0.), (x, 900.)));
    }
    for i in 0..=3 {
        let y = 300. * f64::from(i);
        body.push_str(&line_ent((dx, y), (dx + 1200., y)));
    }
    for (x, y) in [(150., 150.), (750., 450.), (1050., 750.)] {
        body.push_str(&format!("0\nCIRCLE\n8\n0\n10\n{}\n20\n{y}\n40\n60\n", x + dx));
    }
    body
}

fn alignment_marks(x: f64) -> String {
    format!("0\nTEXT\n8\n0\n10\n100\n20\n950\n40\n50\n1\nA1\n\
             0\nTEXT\n8\n0\n10\n{x}\n20\n950\n40\n50\n1\nA2\n")
}

#[test]
fn auto_align_keeps_an_unchanged_grid_when_the_extents_or_one_landmark_change() {
    let dir = hermetic_tempdir();
    let grid = alignment_grid(0.);
    let extra = line_ent((1240., -40.), (1250., -30.));
    for (case, before, after, unchanged) in [
        ("bbox", grid.clone(), format!("{grid}{extra}"), 12),
        ("two", grid.clone() + &alignment_marks(1100.), grid + &alignment_marks(1060.), 13),
    ] {
        let a = write_dxf(dir.path(), &format!("{case}_a.dxf"), PLAIN_HEADER, &before);
        let b = write_dxf(dir.path(), &format!("{case}_b.dxf"), PLAIN_HEADER, &after);
        let plain = diff_json(&a, &b);
        let auto = auto_diff(&a, &b);
        assert_eq!(plain["total_changes"], 1, "{case}: {plain}");
        assert_eq!(auto["alignment"]["applied"], false, "{case}: {}", auto["alignment"]);
        assert_eq!(auto["alignment"]["method"], "already_aligned");
        assert_eq!(auto["alignment"]["scale"], 1.);
        assert_eq!(auto["alignment"]["translation"], json!([0., 0.]));
        assert_eq!(auto["unchanged"], unchanged);
        assert_eq!(auto["changes"], plain["changes"]);
    }
}

#[test]
fn auto_align_preserves_a_real_translation_with_a_small_landmark_residual() {
    let dir = hermetic_tempdir();
    let plan = |dx: f64, residual: f64| {
        let mut body = alignment_grid(dx);
        for (name, x, y) in [("A1", 100., 150.), ("A2", 1100., 150.),
                             ("B1", 100., 750.), ("B2", 1100. + residual, 750.)] {
            body.push_str(&format!("0\nTEXT\n8\n0\n10\n{}\n20\n{y}\n40\n10\n1\n{name}\n", x + dx));
        }
        body
    };
    let a = write_dxf(dir.path(), "baseline.dxf", PLAIN_HEADER, &plan(0., 0.));
    let b = write_dxf(dir.path(), "shifted.dxf", PLAIN_HEADER, &plan(8500., 0.1));
    let auto = auto_diff(&a, &b);
    assert_eq!(auto["alignment"]["applied"], true, "{auto}");
    assert!(num(&auto["alignment"], "rms_error") > 0.);
    assert_eq!(auto["unchanged"], 16);
}

#[test]
fn auto_align_needs_evidence_beyond_a_two_point_fit_but_accepts_a_real_grid_shift() {
    let dir = hermetic_tempdir();
    let a = write_dxf(dir.path(), "marks_a.dxf", PLAIN_HEADER, &alignment_marks(1100.));
    let b = write_dxf(dir.path(), "marks_b.dxf", PLAIN_HEADER, &alignment_marks(1060.));
    assert_eq!(auto_diff(&a, &b)["alignment"]["applied"], false);
    let a = write_dxf(dir.path(), "grid_a.dxf", PLAIN_HEADER, &alignment_grid(0.));
    let b = write_dxf(dir.path(), "grid_b.dxf", PLAIN_HEADER, &alignment_grid(8500.));
    let auto = auto_diff(&a, &b);
    assert_eq!(auto["alignment"]["applied"], true, "{auto}");
    assert_eq!(auto["alignment"]["method"], "bbox_fallback");
    assert_eq!(auto["unchanged"], 12);
    assert_eq!(auto["total_changes"], 0);
}

#[test]
fn auto_align_recognizes_complete_exploded_outlines_in_both_directions() {
    let tmp = hermetic_tempdir();
    let shifted = [16000., 24000., 22000., 28000.];
    let a = write_dxf(tmp.path(), "joined.dxf", PLAIN_HEADER, &rect_lwpoly(RECT));
    let b = write_dxf(tmp.path(), "split.dxf", PLAIN_HEADER, &rect_lines(shifted, 0.));
    for (from, to, count) in [(&a, &b, 4), (&b, &a, 1)] {
        let diff = auto_diff(from, to);
        assert_eq!(diff["alignment"]["applied"], true);
        assert_eq!(diff["total_changes"], 0);
        assert_eq!(diff["representation_only_total"], count);
    }
    let partial = rect_lines(shifted, 0.).replacen("11\n22000.0", "11\n20000.0", 1);
    assert_ne!(partial, rect_lines(shifted, 0.));
    let c = write_dxf(tmp.path(), "partial.dxf", PLAIN_HEADER, &partial);
    assert_eq!(auto_diff(&a, &c)["alignment"]["applied"], false);
    assert_eq!(auto_diff(&c, &a)["alignment"]["applied"], false);
}

/// #1665: both lines fit the middle-height leg, only the lower one fits the other.
/// Together they must provide one more correspondence beyond the two text marks.
#[test]
fn auto_align_exploded_outline_can_reassign_an_earlier_leg() {
    let tmp = hermetic_tempdir();
    let marks = |x: i32| {
        format!("0\nTEXT\n8\n0\n10\n{x}\n20\n0\n40\n3\n1\nP0\n\
                 0\nTEXT\n8\n0\n10\n{}\n20\n0\n40\n3\n1\nP1\n", x + 200)
    };
    let line = |y: &str, layer: &str| {
        format!("0\nLINE\n8\n{layer}\n10\n0\n20\n{y}\n11\n10\n21\n60.4\n")
    };
    let lower = line("60", "0");
    let upper = line("60.8", "0");
    for (first, last) in [("60.4", "60"), ("60", "60.4")] {
        let poly = format!("0\nLWPOLYLINE\n8\n0\n90\n3\n70\n0\n\
                            10\n500\n20\n{first}\n10\n510\n20\n60.4\n10\n500\n20\n{last}\n");
        let b = write_dxf(tmp.path(), "joined.dxf", PLAIN_HEADER, &(marks(500) + &poly));
        for (lines, complete) in [
            (format!("{lower}{upper}"), true),
            (format!("{upper}{lower}"), true),
            (lower.clone(), false),
            (format!("{lower}{}", line("60.8", "OTHER")), false),
        ] {
            let a = write_dxf(tmp.path(), "lines.dxf", PLAIN_HEADER, &(marks(0) + &lines));
            for (from, to, dx) in [(&a, &b, 500.), (&b, &a, -500.)] {
                let d = run_json(&[
                    "diff", path_str(from), path_str(to), "--auto-align", "--tol", "0.5", "--json",
                ]);
                let result = &d["alignment"];
                assert_eq!(result["applied"], complete, "{first} {lines:?} {dx}: {result}");
                if complete {
                    assert_eq!(result["translation"], json!([dx, 0.]));
                    // The final diff must accept the pairing the alignment evidence accepted:
                    // explode/join only, never the LINEs removed and the polyline added.
                    let tag = format!("{first} {lines:?} {dx}");
                    assert_eq!(d["total_changes"], 0, "{tag}: {d}");
                    assert_eq!(d["changes"], json!([]), "{tag}: {d}");
                    // Counted on the `to` side: the one polyline, or both LINEs.
                    let to_side = if dx > 0. { 1 } else { 2 };
                    assert_eq!(d["representation_only_total"], to_side, "{tag}: {d}");
                }
            }
        }
    }
}

/// 复核 #1218：炸开轮廓作对齐证据时，边集必须与 diff 实际画出的边一致。
/// 首尾顶点重复的闭合 LWPOLYLINE（零长闭合边）应跳过零长边而非整体作废；开放多段线末顶点
/// 的 bulge 不属于任何边，不得因此拒绝；直边按拱高 0.5·弦长·|bulge| 判定。
/// 反例：任一实际画出的边（含闭合边、开放多段线最后一条边）拱高超容差，都不得当作直边证据。
#[test]
fn auto_align_exploded_outline_edges_follow_the_drawn_geometry() {
    let tmp = hermetic_tempdir();
    let [x0, y0, x1, y1] = RECT;
    let shifted = [16000., 24000., 22000., 28000.];
    let lwpoly = |pts: &[(f64, f64, f64)], closed: bool| {
        let mut s = format!("0\nLWPOLYLINE\n8\n0\n90\n{}\n70\n{}\n", pts.len(), u8::from(closed));
        for &(x, y, b) in pts {
            s += &format!("10\n{x:?}\n20\n{y:?}\n");
            if b != 0. {
                s += &format!("42\n{b:?}\n");
            }
        }
        s
    };
    let ring = |bulges: [f64; 5]| {
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]
            .into_iter()
            .zip(bulges)
            .map(|((x, y), b)| (x, y, b))
            .collect::<Vec<_>>()
    };
    let lines = write_dxf(tmp.path(), "lines.dxf", PLAIN_HEADER, &rect_lines(shifted, 0.));

    let repeated_close = ring([0.; 5]);
    let mut micro = ring([0.; 5]);
    micro.pop();
    micro[0].2 = 1e-12;
    for (tag, body) in [
        ("repeated_close", lwpoly(&repeated_close, true)),
        ("micro_bulge", lwpoly(&micro, true)),
    ] {
        let poly = write_dxf(tmp.path(), &format!("{tag}.dxf"), PLAIN_HEADER, &body);
        for (from, to, count) in [(&poly, &lines, 4), (&lines, &poly, 1)] {
            let diff = auto_diff(from, to);
            assert_eq!(diff["alignment"]["applied"], true, "{tag}: {}", diff["alignment"]);
            assert_eq!(diff["total_changes"], 0, "{tag}: {diff}");
            assert_eq!(diff["representation_only_total"], count, "{tag}: {diff}");
        }
    }

    // 开放多段线首尾闭合、末顶点带 bulge=0.5：该 bulge 不对应任何边，轮廓仍是对齐证据
    let trailing = write_dxf(
        tmp.path(),
        "trailing.dxf",
        PLAIN_HEADER,
        &lwpoly(&ring([0., 0., 0., 0., 0.5]), false),
    );
    for (from, to, dx) in [(&trailing, &lines, 15000.), (&lines, &trailing, -15000.)] {
        let alignment = &auto_diff(from, to)["alignment"];
        assert_eq!(alignment["applied"], true, "trailing: {alignment}");
        assert_eq!(alignment["translation"][0], dx, "trailing: {alignment}");
    }

    // 反例：bulge 0.05 在 6 m / 4 m 边上拱高 ≥ 100 mm，远超容差，均不得当直边证据
    let mut closing = ring([0.; 5]);
    closing.pop();
    closing[3].2 = 0.05;
    let mut first = ring([0.; 5]);
    first.pop();
    first[0].2 = 0.05;
    for (tag, body) in [
        ("closing_edge", lwpoly(&closing, true)),
        ("first_edge", lwpoly(&first, true)),
        ("last_open_edge", lwpoly(&ring([0., 0., 0., 0.05, 0.]), false)),
    ] {
        let poly = write_dxf(tmp.path(), &format!("{tag}.dxf"), PLAIN_HEADER, &body);
        assert_eq!(auto_diff(&poly, &lines)["alignment"]["applied"], false, "{tag}");
        assert_eq!(auto_diff(&lines, &poly)["alignment"]["applied"], false, "{tag}");
    }
}

#[test]
fn auto_align_keeps_color_changes_on_translated_lines() {
    let tmp = hermetic_tempdir();
    let a = write_dxf(tmp.path(), "old.dxf", PLAIN_HEADER, &rect_lines(RECT, 0.));
    let colored = rect_lines([16000., 24000., 22000., 28000.], 0.)
        .replace("LINE\n", "LINE\n62\n2\n");
    let b = write_dxf(tmp.path(), "new.dxf", PLAIN_HEADER, &colored);
    let diff = auto_diff(&a, &b);
    assert_eq!(diff["alignment"]["applied"], true);
    assert_eq!(diff["modified"], 4);
    assert_eq!(diff["total_changes"], 4);
}

/// 闭合 LWPOLYLINE 矩形 ↔ 4 条 LINE 只是表示差异（representation_only_changes，changes 为空）；
/// 任一边平移 0.05 × 跨度属真实编辑，不得归为 representation_only
#[test]
fn diff_explode_join_is_representation_only() {
    let tmp = hermetic_tempdir();
    let span = (RECT[2] - RECT[0]).max(RECT[3] - RECT[1]);
    let tol = 1e-9 * span;
    let a = write_dxf(tmp.path(), "a.dxf", PLAIN_HEADER, &(rect_lwpoly(RECT) + CIRCLE));
    let b = write_dxf(tmp.path(), "b.dxf", PLAIN_HEADER, &(rect_lines(RECT, 0.0) + CIRCLE));
    let c = write_dxf(
        tmp.path(),
        "c.dxf",
        PLAIN_HEADER,
        &(rect_lines(RECT, 0.05 * span) + CIRCLE),
    );

    // 闭合多段线 → 4 条 LINE
    let ab = diff_json(&a, &b);
    assert_eq!(ab["total_changes"].as_u64(), Some(0), "diff a b total_changes");
    assert_eq!(
        ab["changes"].as_array().map(Vec::len),
        Some(0),
        "diff a b changes: {}",
        ab["changes"]
    );
    for key in ["added", "removed", "modified"] {
        assert_eq!(ab[key].as_u64(), Some(0), "diff a b {key}");
    }
    let ro = representation_only(&ab);
    assert_eq!(ro.len(), 4, "diff a b representation_only_changes: {ro:?}");
    let mut union = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for item in ro {
        assert_eq!(item["status"], "representation_only", "{item}");
        assert_eq!(item["entity_type"], "LINE", "{item}");
        assert_eq!(item["layer"], "0", "{item}");
        let bb = bbox4(&item["bbox"]);
        union = [
            union[0].min(bb[0]),
            union[1].min(bb[1]),
            union[2].max(bb[2]),
            union[3].max(bb[3]),
        ];
    }
    assert!(
        union.iter().zip(RECT).all(|(u, r)| (u - r).abs() <= tol),
        "representation_only bbox union {union:?} vs {RECT:?} (tol {tol:e})"
    );

    // 反向：4 条 LINE → 闭合多段线
    let ba = diff_json(&b, &a);
    assert_eq!(ba["total_changes"].as_u64(), Some(0), "diff b a total_changes");
    let ro = representation_only(&ba);
    assert_eq!(ro.len(), 1, "diff b a representation_only_changes: {ro:?}");
    assert_eq!(ro[0]["entity_type"], "LWPOLYLINE", "diff b a representation_only");

    // 扰动：上边平移 0.05 × 跨度；只断言不被吸收为表示差异，不固化具体增删分类
    let ac = diff_json(&a, &c);
    let ro = representation_only(&ac);
    assert!(ro.is_empty(), "diff a c must not be representation-only: {ro:?}");
    let n = ac["total_changes"]
        .as_u64()
        .unwrap_or_else(|| panic!("diff a c total_changes missing: {ac}"));
    assert!(n >= 1, "diff a c reported no change for a shifted edge");
}

/// 图层 0 上的 LWPOLYLINE，顶点为 (x, y, bulge)；bulge 为 0 时不写 42 组码
fn lwpoly_bulged(pts: &[(f64, f64, f64)], closed: bool) -> String {
    let mut s = format!(
        "0\nLWPOLYLINE\n8\n0\n90\n{}\n70\n{}\n",
        pts.len(),
        u8::from(closed)
    );
    for &(x, y, b) in pts {
        s += &format!("10\n{x:?}\n20\n{y:?}\n");
        if b != 0.0 {
            s += &format!("42\n{b:?}\n");
        }
    }
    s
}

/// #1143：Tier 3 判“直边”必须按拱高 0.5·弦长·|bulge| 与 diff 容差比较，而非写死 |bulge| <= 1e-4。
/// 100 m 弦上 bulge = 9.9e-5（拱高 4.95 mm）的 LINE → LWPOLYLINE 是真实圆弧编辑，双向都不得
/// 归为 representation_only；拱高远低于容差的微凸、以及开放多段线末顶点上无对应边的凸度，仍属表示差异。
#[test]
fn diff_line_to_micro_bulged_lwpoly_uses_sagitta_tolerance() {
    const CHORD: f64 = 100_000.0;
    let tmp = hermetic_tempdir();
    // 外框让图幅对角线约 108 m，默认容差 ≈ 0.1 mm，与 4.95 mm 拱高拉开数量级
    let frame = lwpoly_bulged(
        &[
            (0.0, -20_000.0, 0.0),
            (CHORD, -20_000.0, 0.0),
            (CHORD, 20_000.0, 0.0),
            (0.0, 20_000.0, 0.0),
        ],
        true,
    );
    let wall = |pts: &[(f64, f64, f64)]| frame.clone() + &lwpoly_bulged(pts, false);
    let base = write_dxf(
        tmp.path(),
        "line.dxf",
        PLAIN_HEADER,
        &(frame.clone() + &line_ent((0.0, 0.0), (CHORD, 0.0))),
    );
    let bowed = write_dxf(
        tmp.path(),
        "bowed.dxf",
        PLAIN_HEADER,
        &wall(&[(0.0, 0.0, 9.9e-5), (CHORD, 0.0, 0.0)]),
    );
    let flat = write_dxf(
        tmp.path(),
        "flat.dxf",
        PLAIN_HEADER,
        &wall(&[(0.0, 0.0, 1e-10), (CHORD, 0.0, 0.0)]),
    );
    let trailing = write_dxf(
        tmp.path(),
        "trailing.dxf",
        PLAIN_HEADER,
        &wall(&[(0.0, 0.0, 0.0), (CHORD, 0.0, 0.5)]),
    );

    // 反例：4.95 mm 拱高 ≫ 容差，双向都必须进 changes，不得吸收为表示差异
    for (a, b, tag) in [(&base, &bowed, "line->bowed"), (&bowed, &base, "bowed->line")] {
        let v = diff_json(a, b);
        let ro = representation_only(&v);
        assert!(ro.is_empty(), "{tag}: 4.95 mm arc edit hidden as representation_only: {ro:?}");
        let n = v["total_changes"]
            .as_u64()
            .unwrap_or_else(|| panic!("{tag}: total_changes missing: {v}"));
        assert!(n >= 1, "{tag}: arc edit reported no change: {v}");
    }

    // 正例：拱高 5e-6 mm 的微凸、开放多段线末顶点凸度（无对应边）都只是 LINE ↔ LWPOLYLINE 表示差异
    for (b, tag) in [(&flat, "line->flat"), (&trailing, "line->trailing")] {
        let v = diff_json(&base, b);
        assert_eq!(v["total_changes"].as_u64(), Some(0), "{tag}: {v}");
        let ro = representation_only(&v);
        assert_eq!(ro.len(), 1, "{tag}: representation_only_changes: {ro:?}");
        assert_eq!(ro[0]["entity_type"], "LWPOLYLINE", "{tag}: {ro:?}");
    }
}

/// A single open zigzag and its equivalent LINE entities.
fn polyline_segments(path: &Path, segments: usize, exploded: bool) {
    use acadrust::entities::{Line, LwPolyline};
    use acadrust::{CadDocument, DxfWriter, EntityType, Vector2};

    let mut doc = CadDocument::new();
    let vertex = |i: usize| Vector2::new(i as f64, (i % 2) as f64);
    if exploded {
        for i in 0..segments {
            let (a, b) = (vertex(i), vertex(i + 1));
            let line = Line::from_coords(a.x, a.y, 0., b.x, b.y, 0.);
            doc.add_entity(EntityType::Line(line)).unwrap();
        }
    } else {
        let mut polyline = LwPolyline::new();
        for i in 0..=segments {
            polyline.add_point(vertex(i));
        }
        doc.add_entity(EntityType::LwPolyline(polyline)).unwrap();
    }
    DxfWriter::new(&doc).write_to_file(path).unwrap();
}

#[test]
fn diff_representation_list_caps_only_the_reported_rows() {
    let tmp = hermetic_tempdir();
    for count in [500, 501] {
        let a = tmp.path().join(format!("poly-{count}.dxf"));
        let b = tmp.path().join(format!("lines-{count}.dxf"));
        polyline_segments(&a, count, false);
        polyline_segments(&b, count, true);
        for (out, total) in [(diff_json(&a, &b), count), (diff_json(&b, &a), 1)] {
            assert_eq!(representation_only(&out).len(), total.min(500));
            assert_eq!(out["representation_only_total"], total);
            assert_eq!(out["representation_only_truncated"], total > 500);
            assert_eq!(out["total_changes"], 0);
            assert_eq!(out["changes_truncated"], false);
            assert_eq!(out["degraded"], false);
        }
    }
}

#[test]
fn diff_representation_budget_is_per_layer_on_either_side() {
    let tmp = hermetic_tempdir();
    let line = tmp.path().join("line.dxf");
    polyline_segments(&line, 1, true);
    for count in [20_000, 20_001] {
        let poly = tmp.path().join(format!("poly-{count}.dxf"));
        polyline_segments(&poly, count, false);
        for out in [diff_json(&poly, &line), diff_json(&line, &poly)] {
            assert!(representation_only(&out).is_empty());
            assert_eq!(out["total_changes"], 2);
            assert_eq!(out["degraded"], count > 20_000);
            if count > 20_000 {
                assert_eq!(
                    out["degraded_reasons"],
                    json!(["resource_limit_exceeded(diff_representation_segment_limit=20000,layers=1,max_segments=20001)"])
                );
            }
        }
    }
}

/// One reference to a 50 m truss, and one to a door drawn in millimetres inside a drawing in metres.
fn block_drawing(dir: &Path, name: &str, truss_deg: f64, door_scale: f64) -> PathBuf {
    let spec = dir.join(format!("{name}.json"));
    let out = dir.join(format!("{name}.dxf"));
    let drawing = json!({
        "units": "m",
        "blocks": [
            {"name": "TRUSS", "entities": [
                {"type": "line", "layer": "0", "from": [0, 0], "to": [50, 0]},
                {"type": "line", "layer": "0", "from": [0, 1], "to": [50, 1]}]},
            {"name": "DOOR_MM", "entities": [
                {"type": "line", "layer": "0", "from": [0, 0], "to": [900, 0]},
                {"type": "line", "layer": "0", "from": [900, 0], "to": [900, 40]}]}
        ],
        "entities": [
            {"type": "insert", "layer": "0", "block": "TRUSS", "at": [10, 10],
             "rotation_deg": truss_deg},
            {"type": "insert", "layer": "0", "block": "DOOR_MM", "at": [30, 40],
             "scale": door_scale}
        ]
    });
    std::fs::write(&spec, drawing.to_string()).unwrap();
    run_json(&["annotate", "--create", path_str(&spec), "-o", path_str(&out), "--json"]);
    out
}

/// A block reference is unchanged only if no part of it moved by more than the tolerance. A turn of
/// 0.2 degrees moves the far end of the truss by 17 cm, and a scale of 0.0015 instead of 0.001 makes
/// the door half as wide again.
#[test]
fn diff_reports_a_small_turn_or_scale_change_of_a_block_reference() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let old = block_drawing(dir, "old", 0.0, 0.001);
    let same = block_drawing(dir, "same", 0.0, 0.001);
    let turned = block_drawing(dir, "turned", 0.2, 0.001);
    let wider = block_drawing(dir, "wider", 0.0, 0.0015);
    let diff = |new: &Path, tol: &[&str]| {
        let v = run_json(&[&["diff", path_str(&old), path_str(new), "--json"], tol].concat());
        let counts = ["added", "removed", "modified"].map(|k| v[k].as_u64().expect(k));
        assert_eq!(counts[..2], [0, 0], "{v}");
        counts[2]
    };
    assert_eq!(diff(&same, &[]), 0);
    assert_eq!(diff(&turned, &[]), 1);
    assert_eq!(diff(&turned, &["--tol", "0.1"]), 1);
    assert_eq!(diff(&turned, &["--tol", "0.5"]), 0);
    assert_eq!(diff(&wider, &[]), 1);
    assert_eq!(diff(&wider, &["--tol", "0.1"]), 1);
}

/// A line, and a reference to a block with another line. `dashed` is how the drawing spells the
/// name of its linetype.
fn styled_drawing(dir: &Path, name: &str, dashed: &str, line: Value, in_block: Value) -> PathBuf {
    let styled = |mut entity: Value, own: Value| {
        entity.as_object_mut().unwrap().extend(own.as_object().unwrap().clone());
        entity
    };
    let long = json!({"type": "line", "layer": "0", "from": [0, 0], "to": [100, 0]});
    let short = json!({"type": "line", "layer": "0", "from": [0, 0], "to": [20, 0]});
    let drawing = json!({
        "units": "mm",
        "linetypes": [{"name": dashed, "pattern": [12.7, -6.35]}],
        "blocks": [{"name": "MARK", "entities": [styled(short, in_block)]}],
        "entities": [
            styled(long, line),
            {"type": "insert", "layer": "0", "block": "MARK", "at": [0, 50]}
        ]
    });
    let (spec, out) = (dir.join(format!("{name}.json")), dir.join(format!("{name}.dxf")));
    std::fs::write(&spec, drawing.to_string()).unwrap();
    run_json(&["annotate", "--create", path_str(&spec), "-o", path_str(&out), "--json"]);
    out
}

/// Linetype and lineweight count like the color: as stored on the object, at the top level and
/// inside a block. No linetype means ByLayer, and the case of a name does not matter.
#[test]
fn diff_reports_linetype_and_lineweight() {
    let tmp = hermetic_tempdir();
    let dir = tmp.path();
    let changes = |old: &Path, new: &Path| {
        let v = diff_json(old, new);
        let changes = v["changes"].as_array().unwrap_or_else(|| panic!("changes missing: {v}"));
        let text = |c: &Value, key: &str| c[key].as_str().expect(key).to_owned();
        let found = changes.iter().map(|c| ["status", "entity_type", "detail"].map(|k| text(c, k)));
        found.collect::<Vec<_>>()
    };
    let plain = styled_drawing(dir, "plain", "DASHED", json!({}), json!({}));
    let by_layer = json!({"linetype": "ByLayer", "lineweight": "ByLayer"});
    let same = styled_drawing(dir, "same", "DASHED", by_layer.clone(), by_layer);
    assert!(changes(&plain, &same).is_empty());

    let own = |linetype: &str| json!({"linetype": linetype, "lineweight": 50});
    let upper = styled_drawing(dir, "upper", "DASHED", own("DASHED"), own("DASHED"));
    let mixed = styled_drawing(dir, "mixed", "Dashed", own("Dashed"), own("Dashed"));
    assert!(changes(&upper, &mixed).is_empty());

    for (field, value) in [("linetype", json!("DASHED")), ("lineweight", json!(50))] {
        let own = json!({field: value});
        let line = styled_drawing(dir, field, "DASHED", own.clone(), json!({}));
        let detail = format!("{field} changed");
        assert_eq!(changes(&plain, &line), [["modified", "LINE", detail.as_str()]]);

        let block = styled_drawing(dir, &format!("{field}-block"), "DASHED", json!({}), own);
        let found = changes(&plain, &block);
        assert_eq!(found.len(), 1, "{field}: {found:?}");
        assert_eq!(found[0][..2], ["modified", "INSERT"], "{field}: {found:?}");
    }
}

#[test]
fn diff_reserves_coincident_geometry_before_tolerance_neighbors() {
    let tmp = hermetic_tempdir();
    // The three diagonal offsets land in the same signature cell. Each
    // extreme is near zero, but the two extremes are outside tolerance.
    let drawing = |name: &str, offsets: &[f64]| {
        let mut lines = line_ent((-1., 0.), (999_999., 0.));
        lines.push_str(&line_ent((1., 0.), (1_000_001., 0.)));
        for &d in offsets {
            lines.push_str(&line_ent((d, d), (1_000_000. + d, d)));
        }
        write_dxf(tmp.path(), name, PLAIN_HEADER, &lines)
    };
    let a = drawing("a.dxf", &[0.4, 0., -0.4]);
    let b = drawing("b.dxf", &[-0.4, 0.4, 0.]);
    for (left, right) in [(&a, &a), (&a, &b), (&b, &a)] {
        let result = diff_json(left, right);
        assert_eq!(result["unchanged"], 5, "{result}");
        assert_eq!(result["total_changes"], 0, "{result}");
    }
    let moved = drawing("moved.dxf", &[0.4, 0., 0.4]);
    let result = diff_json(&a, &moved);
    assert_eq!(result["unchanged"], 4, "{result}");
    assert_eq!(result["modified"], 1, "{result}");
    let extra = drawing("extra.dxf", &[0.4, 0., -0.4, 0.]);
    assert_eq!(diff_json(&a, &extra)["added"], 1);
    assert_eq!(diff_json(&extra, &a)["removed"], 1);
}

/// 合入 #1218 后，`--auto-align` 判定对齐是否“有改善”所用的证据计数，必须与最终 diff
/// 共用“先锁定逐位重合对、再收容差邻居”的同一配对：容差内距离不具传递性，
/// 否则自比较也会被链中间成员吃掉配对、把两端误报为编辑。
/// 反例：一根线真实移出容差，在 `--auto-align` 下仍须报 modified，且不得诱发对齐。
#[test]
fn auto_align_evidence_reserves_coincident_geometry_before_tolerance_neighbors() {
    let tmp = hermetic_tempdir();
    let drawing = |name: &str, offsets: &[f64]| {
        let mut lines = line_ent((-1., 0.), (999_999., 0.));
        lines.push_str(&line_ent((1., 0.), (1_000_001., 0.)));
        for &d in offsets {
            lines.push_str(&line_ent((d, d), (1_000_000. + d, d)));
        }
        write_dxf(tmp.path(), name, PLAIN_HEADER, &lines)
    };
    let a = drawing("a.dxf", &[0.4, 0., -0.4]);
    let b = drawing("b.dxf", &[-0.4, 0.4, 0.]);
    for (left, right) in [(&a, &a), (&a, &b), (&b, &a)] {
        let auto = auto_diff(left, right);
        assert_eq!(auto["alignment"]["applied"], false, "{}", auto["alignment"]);
        assert_eq!(auto["alignment"]["method"], "already_aligned", "{}", auto["alignment"]);
        assert_eq!(auto["unchanged"], 5, "{auto}");
        assert_eq!(auto["total_changes"], 0, "{auto}");
    }
    let moved = drawing("moved.dxf", &[0.4, 0., 0.4]);
    let auto = auto_diff(&a, &moved);
    assert_eq!(auto["alignment"]["applied"], false, "{}", auto["alignment"]);
    assert_eq!(auto["unchanged"], 4, "{auto}");
    assert_eq!(auto["modified"], 1, "{auto}");
    assert_eq!(auto["changes"], diff_json(&a, &moved)["changes"]);
}
