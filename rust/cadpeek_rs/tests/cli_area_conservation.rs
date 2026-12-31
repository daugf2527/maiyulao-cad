#![cfg(feature = "cli")]
//! 模型空间闭环面积在 audit / measure / measure --loops 三条管线间守恒、--bbox 坐标顺序无关、
//! --bbox 闭环过滤采用包含关系 —— CLI 黑盒测试
use serde_json::Value;
use std::path::{Path, PathBuf};

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

/// 断言成功退出并返回原始 stdout（--bbox 顺序无关性按字节比较）
fn run_ok_stdout(args: &[&str]) -> Vec<u8> {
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
    out.stdout
}

fn parse_json(args: &[&str], stdout: &[u8]) -> Value {
    serde_json::from_slice(stdout).unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

fn run_json(args: &[&str]) -> Value {
    parse_json(args, &run_ok_stdout(args))
}

/// `<base> --bbox=<bbox> --json`：单参数形式，负数首值不会被 clap 当作 flag
fn run_with_bbox(base: &[&str], bbox: &str) -> Vec<u8> {
    let flag = format!("--bbox={bbox}");
    run_ok_stdout(&[base, &[flag.as_str(), "--json"]].concat())
}

fn public_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel)
}

/// 先复制进 TempDir 再以绝对路径调用（输入保护：除 annotate 外，写文件的命令不检查输出路径是否就是
/// 输入文件，误用时会静默覆盖源图纸）；保留 xref_office/ 相对子目录
fn stage(tmp: &Path, rel: &str) -> PathBuf {
    let dst = tmp.join(rel);
    std::fs::create_dir_all(dst.parent().expect("staged path has a parent"))
        .expect("create staging dir");
    std::fs::copy(public_fixture(rel), &dst).unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    dst
}

const DXF_HEAD: &str = "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nLAYER\n70\n1\n0\nLAYER\n2\n0\n70\n0\n62\n7\n6\nCONTINUOUS\n0\nENDTAB\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n";
const DXF_TAIL: &str = "0\nENDSEC\n0\nEOF\n";

fn write_dxf(dir: &Path, name: &str, entities: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("{DXF_HEAD}{entities}{DXF_TAIL}")).expect("write synthetic dxf");
    p
}

/// 闭合矩形 LWPOLYLINE（70=1），r = [x0, y0, x1, y1]，坐标用 {:.4} 写出
fn rect_lwpoly(r: [f64; 4]) -> String {
    let [x0, y0, x1, y1] = r;
    format!(
        "0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n\
10\n{x0:.4}\n20\n{y0:.4}\n10\n{x1:.4}\n20\n{y0:.4}\n10\n{x1:.4}\n20\n{y1:.4}\n10\n{x0:.4}\n20\n{y1:.4}\n"
    )
}

fn num(v: &Value, key: &str, tag: &str) -> f64 {
    v[key]
        .as_f64()
        .unwrap_or_else(|| panic!("{tag}: `{key}` missing or not a number"))
}

fn arr<'a>(v: &'a Value, key: &str, tag: &str) -> &'a [Value] {
    v[key]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: `{key}` missing or not an array"))
}

/// [x0, y0, x1, y1] JSON 数组 → f64
fn bbox4(v: &Value, tag: &str) -> [f64; 4] {
    let a = v
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: bbox is not a JSON array: {v}"));
    assert_eq!(a.len(), 4, "{tag}: bbox must have 4 components: {v}");
    [0, 1, 2, 3].map(|i| {
        a[i].as_f64()
            .unwrap_or_else(|| panic!("{tag}: bbox[{i}] not a number: {v}"))
    })
}

/// 前置守卫：面积守恒只在模型空间断言（已知缺陷：图纸空间布局上 audit / measure / measure --loops 的
/// 逐环字段、合计与视口模型面积取自混合场景或分叉的实现，三管线不守恒），且闭环提取未降级为不完整
fn assert_model_space_complete(tag: &str, v: &Value) {
    assert_eq!(
        v["active_layout"].as_str(),
        Some("Model"),
        "{tag}: active_layout"
    );
    assert_eq!(
        v["loops_incomplete"].as_bool(),
        Some(false),
        "{tag}: loops_incomplete"
    );
}

/// audit / measure / measure --loops 的净、毛面积精确相等
/// （三者同源 compute_closed_loops 且同经 round_sig12 序列化，实测 JSON 文本一致，故用精确相等）
fn assert_area_conserved(tag: &str, aud: &Value, mea: &Value, lps: &Value) {
    let net = num(aud, "total_net_area_cad", tag);
    let gross = num(aud, "total_gross_area_cad", tag);
    for (name, v) in [("measure", mea), ("measure --loops", lps)] {
        assert_eq!(
            num(v, "total_net_area", tag),
            net,
            "{tag}: {name} vs audit net area"
        );
        assert_eq!(
            num(v, "total_gross_area", tag),
            gross,
            "{tag}: {name} vs audit gross area"
        );
    }
}

/// 逐环面积：audit.top_loops[].area_cad 经 r2（2 位小数）序列化，measure --loops 的 loops[].area 经
/// round_sig12（12 位有效数字）序列化。两侧相对同一精确值的舍入误差分别不超过 0.005 与 round_sig12 的
/// 半单位 0.5 × 10^(floor(log10|v|) − 11)，外加 1e-12 × (1 + |v|) 吸收浮点表示误差 —— 这是序列化精度界，
/// 不是几何容差
fn assert_area_r2_vs_sig12(tag: &str, r2_area: f64, sig12_area: f64) {
    let sig12_half_unit = if sig12_area == 0.0 {
        0.0
    } else {
        0.5 * 10f64.powi(sig12_area.abs().log10().floor() as i32 - 11)
    };
    let tol = 0.005 + sig12_half_unit + 1e-12 * (1.0 + sig12_area.abs());
    assert!(
        (r2_area - sig12_area).abs() <= tol,
        "{tag}: 2-decimal {r2_area} vs 12-significant-digit {sig12_area} (tol {tol:e})"
    );
}

/// 逐环 bbox：audit.top_loops[].bbox 经 r2（2 位小数）序列化，measure --loops 的 loops[].bbox 不取整：
/// 允许末位半单位 0.005，外加 1e-12 × (1 + |v|) 吸收浮点表示误差 —— 这是序列化精度界，不是几何容差
fn assert_matches_r2(tag: &str, rounded: f64, exact: f64) {
    let tol = 0.005 + 1e-12 * (1.0 + exact.abs());
    assert!(
        (rounded - exact).abs() <= tol,
        "{tag}: 2-decimal {rounded} vs exact {exact} (tol {tol:e})"
    );
}

fn assert_close(tag: &str, actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "{tag}: {actual} vs expected {expected} (tol {tol:e})"
    );
}

/// 模型空间公开样本（全部 active_layout == Model）。
/// 不含 PaperSpace 样本（见 assert_model_space_complete）；
/// 不含 canteen：audit.top_loops 最多输出 500 个环，而 canteen 有 19081 个闭环（loops_truncated = true），
/// 逐环对齐的前提不成立；且 debug 构建下三条管线合计约 22 s。并行 noding 预算超限时 degraded_reasons
/// 随线程调度变化的已知缺陷只在显式把 CADPEEK_NODING_BUDGET_MS 设得很小时出现（实测 100 ms 降级、
/// 1000 ms 不降级），hermetic_cmd 已清除该变量，默认预算下不可达，不是排除理由。
/// 全文不使用比例缩放参数（已知缺陷：measure --loops --scale 对已按 12 位有效数字取整的面积再缩放，
/// 总面积末位与 measure 不一致）。
const MODEL_SAMPLES: [&str; 7] = [
    "mechanical_example-imperial.dwg",
    "architectural_example-imperial.dwg",
    "map-of-uae.dwg",
    "title_block-iso.dwg",
    "sample_AC1018.dwg",
    "xref_office/title-block.dwg",
    "xref_office/Landscaping_REV1.dwg",
];

/// 模型空间 audit / measure / measure --loops 的总面积精确守恒，闭环计数一致，
/// audit.top_loops 与 measure --loops 逐环（同序）图层、面积、bbox 在两侧的序列化精度内一致
#[test]
fn model_space_area_conserved_across_audit_measure_loops() {
    let tmp = hermetic_tempdir();
    let staged: Vec<PathBuf> = MODEL_SAMPLES
        .iter()
        .map(|rel| stage(tmp.path(), rel))
        .collect();
    for (rel, src) in MODEL_SAMPLES.iter().zip(&staged) {
        let f = path_str(src);
        let aud = run_json(&["audit", f, "--json"]);
        let mea = run_json(&["measure", f, "--json"]);
        let lps = run_json(&["measure", f, "--loops", "--limit", "0", "--json"]);
        assert_model_space_complete(&format!("{rel} audit"), &aud);
        assert_model_space_complete(&format!("{rel} measure"), &mea);
        assert_model_space_complete(&format!("{rel} measure --loops"), &lps);
        assert_eq!(
            aud["loops_truncated"].as_bool(),
            Some(false),
            "{rel}: audit.loops_truncated"
        );

        assert_area_conserved(rel, &aud, &mea, &lps);

        let top = arr(&aud, "top_loops", rel);
        let loops = arr(&lps, "loops", rel);
        let n = aud["closed_loops_count"]
            .as_u64()
            .unwrap_or_else(|| panic!("{rel}: audit.closed_loops_count missing"));
        assert!(
            n > 0,
            "{rel}: no closed loops, per-loop checks would be vacuous"
        );
        assert_eq!(
            [
                aud["loops_total"].as_u64(),
                Some(top.len() as u64),
                lps["total"].as_u64(),
                lps["returned"].as_u64(),
                Some(loops.len() as u64),
            ],
            [Some(n); 5],
            "{rel}: [audit.loops_total, len(audit.top_loops), loops.total, loops.returned, \
             len(loops.loops)] vs audit.closed_loops_count"
        );

        for (i, (t, l)) in top.iter().zip(loops).enumerate() {
            let tag = format!("{rel} loop #{i}");
            let layer = l["layer"]
                .as_str()
                .unwrap_or_else(|| panic!("{tag}: loops[].layer missing"));
            assert_eq!(t["layer"].as_str(), Some(layer), "{tag}: layer");
            assert_area_r2_vs_sig12(
                &format!("{tag} area"),
                num(t, "area_cad", &tag),
                num(l, "area", &tag),
            );
            let tb = bbox4(&t["bbox"], &tag);
            let lb = bbox4(&l["bbox"], &tag);
            for (k, (r, e)) in tb.iter().zip(lb).enumerate() {
                assert_matches_r2(&format!("{tag} bbox[{k}]"), *r, e);
            }
        }
    }
}

/// (样本, 以 inspect.bbox 为基准的比例过滤框 [fx0, fy0, fx1, fy1])
const BBOX_CASES: [(&str, [f64; 4]); 4] = [
    ("mechanical_example-imperial.dwg", [0.0, 0.0, 0.6, 0.6]),
    ("mechanical_example-imperial.dwg", [0.0, 0.07, 1.0, 1.0]),
    ("map-of-uae.dwg", [0.1, 0.1, 0.7, 0.8]),
    ("sample_AC1018.dwg", [0.0, 0.0, 0.5, 1.0]),
];

/// --bbox 以正向 / 反向 / 混合坐标顺序传入时 audit、measure、measure --loops 输出字节一致，
/// 同一过滤框下三管线净、毛面积精确守恒，且返回的闭环都落在过滤框内（外扩实现同款尺度相对 eps）
#[test]
fn bbox_filter_order_invariant_and_conserved() {
    let tmp = hermetic_tempdir();
    for (rel, frac) in BBOX_CASES {
        let tag = format!("{rel} {frac:?}");
        let src = stage(tmp.path(), rel);
        let f = path_str(&src);
        let ins = run_json(&["inspect", f, "--json"]);
        let b = &ins["inspect"]["bbox"];
        let (x, y) = (num(b, "xmin", &tag), num(b, "ymin", &tag));
        let (w, h) = (num(b, "width", &tag), num(b, "height", &tag));
        // 实际传入的是 {:.4} 字符串；包含检查用这些字符串的解析值
        let c = [
            x + frac[0] * w,
            y + frac[1] * h,
            x + frac[2] * w,
            y + frac[3] * h,
        ]
        .map(|v| format!("{v:.4}"));
        let fb = c
            .each_ref()
            .map(|s| s.parse::<f64>().expect("formatted coordinate parses"));
        let orders = [
            format!("{},{},{},{}", c[0], c[1], c[2], c[3]), // 正向 x0,y0,x1,y1
            format!("{},{},{},{}", c[2], c[3], c[0], c[1]), // 反向 x1,y1,x0,y0
            format!("{},{},{},{}", c[2], c[1], c[0], c[3]), // 混合 x1,y0,x0,y1
        ];

        let pipelines = [
            vec!["audit", f],
            vec!["measure", f],
            vec!["measure", f, "--loops", "--limit", "0"],
        ];
        let [aud, mea, lps] = pipelines.map(|base| {
            let outs = orders.each_ref().map(|o| run_with_bbox(&base, o));
            assert!(
                outs[1] == outs[0] && outs[2] == outs[0],
                "{tag} `{}`: --bbox order changed output for {orders:?}",
                base.join(" ")
            );
            let v = parse_json(&base, &outs[0]);
            assert_model_space_complete(&format!("{tag} `{}`", base.join(" ")), &v);
            v
        });

        assert_area_conserved(&tag, &aud, &mea, &lps);

        let loops = arr(&lps, "loops", &tag);
        assert!(!loops.is_empty(), "{tag}: filter window selected no loops");
        let eps = 0.002 * (fb[2] - fb[0]).max(fb[3] - fb[1]);
        for (i, lp) in loops.iter().enumerate() {
            let lb = bbox4(&lp["bbox"], &tag);
            let inside = lb[0] >= fb[0] - eps
                && lb[1] >= fb[1] - eps
                && lb[2] <= fb[2] + eps
                && lb[3] <= fb[3] + eps;
            assert!(
                inside,
                "{tag}: loop #{i} bbox {lb:?} not within filter {fb:?} expanded by {eps:e}"
            );
        }
    }
}

// 合成图：外框 O 内含两个子框 A、B。三者长宽比各异、远离原点、不以原点为中心等比缩放
// （避开已知缺陷：关于原点位似的不同闭环在去重时被误判为重复）；子框互不重叠，只用闭合 LWPOLYLINE、
// 不含曲线（避开已知缺陷：LINE 绘制的部分重叠图形的重叠区被当作洞扣除；同层曲线轮廓重叠时整层改用
// 多边形化面积）；不放零长度 / 代理类实体（已知缺陷：measure --bbox 会裁剪部分相交的零长度实体的
// 标记点折线并计入总长度）。
const FRAME_O: [f64; 4] = [1000.0, 500.0, 1900.0, 1100.0];
const FRAME_A: [f64; 4] = [1100.0, 600.0, 1300.0, 700.0];
const FRAME_B: [f64; 4] = [1500.0, 800.0, 1650.0, 1000.0];
/// 外框 O 的面积 900 × 600
const OUTER_AREA: f64 = 540_000.0;

/// 过滤结果中不得出现外框 O（与过滤框相交但不被包含）
fn assert_outer_absent(tag: &str, lps: &Value, tol: f64) {
    for lp in arr(lps, "loops", tag) {
        let a = num(lp, "area", tag);
        assert!(
            (a - OUTER_AREA).abs() > tol,
            "{tag}: enclosing outer frame leaked into filtered loops (area {a})"
        );
    }
}

/// --bbox 闭环过滤用包含关系 —— 与过滤框相交但未被包含的外框不得泄漏到局部子区域
#[test]
fn bbox_loop_filter_uses_containment() {
    let tmp = hermetic_tempdir();
    let dxf = write_dxf(
        tmp.path(),
        "frames.dxf",
        &[FRAME_O, FRAME_A, FRAME_B].map(rect_lwpoly).concat(),
    );
    let f = path_str(&dxf);
    // 尺度相对容差：外框面积 / 外框长边的 1e-9
    let area_tol = 1e-9 * OUTER_AREA;
    let len_tol = 1e-9 * (FRAME_O[2] - FRAME_O[0]);
    let loops_args = ["measure", f, "--loops", "--limit", "0"];

    let all = run_json(&[&loops_args[..], &["--json"]].concat());
    assert_eq!(all["total"].as_u64(), Some(3), "no filter: loops total");
    assert_close(
        "no filter: net area (O - A - B)",
        num(&all, "total_net_area", "no filter"),
        490_000.0,
        area_tol,
    );
    assert_close(
        "no filter: gross area (O)",
        num(&all, "total_gross_area", "no filter"),
        OUTER_AREA,
        area_tol,
    );

    // 只框住 A：外框 O 与窗口相交但不被包含
    let a_fwd = run_with_bbox(&loops_args, "1080,580,1320,720");
    let a = parse_json(&loops_args, &a_fwd);
    assert_eq!(a["total"].as_u64(), Some(1), "A window: loops total");
    let lp = &arr(&a, "loops", "A window")[0];
    assert_close(
        "A window: area",
        num(lp, "area", "A window"),
        20_000.0,
        area_tol,
    );
    let lb = bbox4(&lp["bbox"], "A window");
    for (k, (got, want)) in lb.iter().zip(FRAME_A).enumerate() {
        assert_close(&format!("A window: bbox[{k}]"), *got, want, len_tol);
    }
    assert_outer_absent("A window", &a, area_tol);
    let aud = run_json(&["audit", f, "--bbox=1080,580,1320,720", "--json"]);
    assert_close(
        "A window: audit net area",
        num(&aud, "total_net_area_cad", "A window audit"),
        20_000.0,
        area_tol,
    );
    assert_eq!(
        aud["loops_total"].as_u64(),
        Some(1),
        "A window: audit.loops_total"
    );
    let mea = run_json(&["measure", f, "--bbox=1080,580,1320,720", "--json"]);
    assert_close(
        "A window: measure net area",
        num(&mea, "total_net_area", "A window measure"),
        20_000.0,
        area_tol,
    );
    let a_rev = run_with_bbox(&loops_args, "1320,720,1080,580");
    assert!(
        a_rev == a_fwd,
        "A window: reversed --bbox changed measure --loops output"
    );

    // 只框住 B
    let b = parse_json(
        &loops_args,
        &run_with_bbox(&loops_args, "1480,780,1670,1020"),
    );
    assert_eq!(b["total"].as_u64(), Some(1), "B window: loops total");
    let lp = &arr(&b, "loops", "B window")[0];
    assert_close(
        "B window: area",
        num(lp, "area", "B window"),
        30_000.0,
        area_tol,
    );
    let lb = bbox4(&lp["bbox"], "B window");
    for (k, (got, want)) in lb.iter().zip(FRAME_B).enumerate() {
        assert_close(&format!("B window: bbox[{k}]"), *got, want, len_tol);
    }

    // 框住 A + B：两个子框均被包含，外框仍不泄漏
    let ab = parse_json(
        &loops_args,
        &run_with_bbox(&loops_args, "1080,580,1670,1020"),
    );
    assert_eq!(ab["total"].as_u64(), Some(2), "A+B window: loops total");
    assert_close(
        "A+B window: net area",
        num(&ab, "total_net_area", "A+B window"),
        50_000.0,
        area_tol,
    );
    assert_outer_absent("A+B window", &ab, area_tol);
}

#[test]
fn bbox_clips_both_legs_of_closed_two_vertex_polylines() {
    let tmp = hermetic_tempdir();
    let classic = |flags: u8, vertex_flags: u8| {
        format!(
            "0\nPOLYLINE\n8\n0\n66\n1\n70\n{flags}\n\
             0\nVERTEX\n8\n0\n10\n0\n20\n0\n30\n0\n70\n{vertex_flags}\n\
             0\nVERTEX\n8\n0\n10\n100\n20\n0\n30\n0\n70\n{vertex_flags}\n0\nSEQEND\n"
        )
    };
    for (closed, legs) in [(0, 1.0), (1, 2.0)] {
        let lw = format!(
            "0\nLWPOLYLINE\n8\n0\n90\n2\n70\n{closed}\n10\n0\n20\n0\n10\n100\n20\n0\n"
        );
        for (kind, entity) in [
            ("lw", lw),
            ("2d", classic(closed, 0)),
            ("3d", classic(closed | 8, 32)),
        ] {
            let name = format!("{kind}-{closed}.dxf");
            let path = write_dxf(tmp.path(), &name, &entity);
            let args = ["measure", path_str(&path), "--layout", "Model"];
            let whole = run_json(&[&args[..], &["--json"]].concat());
            assert_eq!(whole["total_linear_length"], 100.0 * legs, "{name}");
            let bbox = "10,-10,90,10";
            let clipped = parse_json(&args, &run_with_bbox(&args, bbox));
            assert_eq!(clipped["total_net_area"], 0.0, "{name}");
            let fast_args = [&args[..], &["--only", "lengths"]].concat();
            let fast = parse_json(&fast_args, &run_with_bbox(&fast_args, bbox));
            for result in [&clipped, &fast] {
                assert_eq!(result["total_linear_length"], 80.0 * legs, "{name}");
                assert_eq!(
                    result["length_basis"]["by_reason"]["linear"]["length"],
                    80.0 * legs,
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn flat_world_bbox_measures_collinear_overlap_only() {
    let tmp = hermetic_tempdir();
    // Horizontal and vertical lines each cross one flat bbox; their intersection
    // with the other bbox is a point, not a length. Include a closed retraced
    // two-vertex polyline to count both clipped traversals.
    let path = write_dxf(
        tmp.path(),
        "flat-bbox.dxf",
        "0\nLINE\n8\n0\n10\n0\n20\n0\n11\n100\n21\n0\n\
         0\nLINE\n8\n0\n10\n50\n20\n-50\n11\n50\n21\n50\n\
         0\nLWPOLYLINE\n8\n0\n90\n2\n70\n1\n10\n100\n20\n0\n10\n0\n20\n0\n",
    );
    let args = ["measure", path_str(&path), "--layout", "Model", "--no-rotate"];
    let fast_args = [&args[..], &["--only", "lengths"]].concat();
    for (bbox, expected) in [
        ("25,0,75,0", 150.0),
        ("75,0,25,0", 150.0),
        ("50,-25,50,25", 50.0),
        ("50,0,50,0", 0.0),
        ("-5,0,105,0", 300.0),
        ("25,-10,75,10", 170.0),
    ] {
        for request in [&args[..], &fast_args[..]] {
            let result = parse_json(request, &run_with_bbox(request, bbox));
            assert_eq!(result["total_linear_length"], expected, "{bbox}");
            assert_eq!(
                result["length_basis"]["by_reason"]["linear"]["length"],
                expected,
                "{bbox}"
            );
        }
    }
}

/// One region boundary reports one number in query, measure, measure --loops and audit (#280).
#[test]
fn region_net_area_agrees_across_verbs() {
    let tmp = hermetic_tempdir();
    let src = stage(tmp.path(), "sample_AC1018.dwg");
    let f = path_str(&src);
    let query = run_json(&["query", f, "--type", "REGION", "--json"]);
    let [row] = arr(&query, "entities", "query") else {
        panic!("one planar face is one row: {query}");
    };
    assert_eq!((row["handle_hex"].as_str(), row["sub_id"].as_str()), (Some("D69"), Some("face/0")));
    assert_eq!(row["closed"].as_bool(), Some(true));
    let area = num(row, "area", "query");
    assert_close("query area", area, 22.66628968179059, 1e-9 * area);

    let audit = run_json(&["audit", f, "--json"]);
    let measure = run_json(&["measure", f, "--json"]);
    let loops = run_json(&["measure", f, "--loops", "--limit", "0", "--json"]);
    assert_area_conserved("REGION", &audit, &measure, &loops);
    let net = num(&measure, "total_net_area", "measure");
    assert_close("measure net", net, 468115.984879, 1e-9 * net);
    for v in [&audit, &measure, &loops] {
        assert_eq!(v["area_certainty"], "exact");
    }
    let of_region = |v: &Value, key| {
        let rows = arr(v, key, key).iter().filter(|l| l["source"] == "region").cloned();
        rows.collect::<Vec<_>>()
    };
    let (listed, top) = (of_region(&loops, "loops"), of_region(&audit, "top_loops"));
    assert_eq!((listed.len(), top.len()), (1, 1));
    assert_area_r2_vs_sig12("measure --loops", num(&top[0], "area_cad", "audit"), num(&listed[0], "area", "loops"));
    assert_close("loop area", num(&listed[0], "area", "loops"), area, 1e-9 * area);
}
