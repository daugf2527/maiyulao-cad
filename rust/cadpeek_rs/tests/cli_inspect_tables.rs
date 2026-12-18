#![cfg(feature = "cli")]
//! 标题栏图号格式拒绝原因（title_block.fields_rejected）与线网表格单元文本拼接 —— CLI 黑盒测试
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_maiyulao-cad");

/// 环境封闭：清除所有 CADPEEK_* / MAIYULAO_* 变量（如 MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN 消融开关）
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

/// 测试临时目录：根部放一个空的 .git 目录。CLI 与 MCP 会从图纸所在目录逐级向上查找
/// .maiyulao-context.toml，遇到含 .git 的目录即停止；没有这个边界时，系统临时目录的祖先
/// 目录（如 /tmp）里的规则包会被加载，改写或打断测试结果。
fn hermetic_tempdir() -> tempfile::TempDir {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir(tmp.path().join(".git")).expect("create .git discovery boundary");
    tmp
}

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

/// 合成 DXF 写入 TempDir，再以绝对路径执行 `inspect <file> [extra..] --json`
fn inspect_dxf(dir: &Path, name: &str, dxf: &str, extra: &[&str]) -> Value {
    let p = dir.join(name);
    std::fs::write(&p, dxf).unwrap_or_else(|e| panic!("write {name}: {e}"));
    let path = p.to_str().expect("utf-8 path");
    run_json(&[&["inspect", path], extra, &["--json"]].concat())
}

/// lib_tests.rs build_sheet_dxf 在 deg=0、sc=1 时的输出：841×594 图框 + 右下角 [641..841]×[0..100]
/// 标题栏线网（'DWG NO' / 'SCALE' 标签-值两格）+ 左上设计说明
fn sheet_dxf(dno: &str, scale: &str) -> String {
    let mut dxf = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
    );
    let lines = [
        // 外框 841×594
        (0.0, 0.0, 841.0, 0.0),
        (841.0, 0.0, 841.0, 594.0),
        (841.0, 594.0, 0.0, 594.0),
        (0.0, 594.0, 0.0, 0.0),
        // 右下角标题栏线网 [641..841, 0..100]
        (641.0, 0.0, 841.0, 0.0),
        (641.0, 25.0, 841.0, 25.0),
        (641.0, 50.0, 841.0, 50.0),
        (641.0, 75.0, 841.0, 75.0),
        (641.0, 100.0, 841.0, 100.0),
        (641.0, 0.0, 641.0, 100.0),
        (700.0, 0.0, 700.0, 50.0),
        (841.0, 0.0, 841.0, 100.0),
    ];
    for (x0, y0, x1, y1) in lines {
        dxf.push_str(&format!(
            "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
        ));
    }
    let texts = [
        (650.0, 84.0, 4.5, "ACME STRUCTURAL CONSULTING CO."),
        (650.0, 58.0, 8.0, "PIER 4 PILE CAP REINFORCEMENT"),
        (650.0, 34.0, 3.5, "DWG NO"),
        (710.0, 34.0, 3.5, dno),
        (650.0, 10.0, 3.5, "SCALE"),
        (710.0, 10.0, 3.5, scale),
        // 左上设计说明（4 行对齐）
        (40.0, 520.0, 4.5, "GENERAL NOTES:"),
        (40.0, 510.0, 4.0, "1. ALL DIMENSIONS ARE IN MILLIMETERS UNLESS NOTED."),
        (40.0, 500.0, 4.0, "2. CONCRETE GRADE SHALL BE C35 PER SPEC."),
        (40.0, 490.0, 4.0, "3. REINFORCEMENT COVER SHALL BE 50MM MINIMUM."),
    ];
    for (x, y, h, txt) in texts {
        dxf.push_str(&format!(
            "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n{h}\n50\n0\n1\n{txt}\n"
        ));
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    dxf
}

/// 3×3 线网表格 [100..220]×[100..145]（列宽 40、行高 15，无嵌套/重叠单元）；TEXT 默认对齐（无 72/73）。
/// cell01（第 0 行第 1 列）的 3 段 (文本, x, y, h) 按给定顺序写入；其余多段单元也故意先写下方/右侧片段
fn grid_dxf(cell01: [(&str, f64, f64, f64); 3]) -> String {
    let mut dxf = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n",
    );
    for y in [145.0, 130.0, 115.0, 100.0] {
        dxf.push_str(&format!(
            "0\nLINE\n8\n0\n10\n100.0\n20\n{y:.1}\n11\n220.0\n21\n{y:.1}\n"
        ));
    }
    for x in [100.0, 140.0, 180.0, 220.0] {
        dxf.push_str(&format!(
            "0\nLINE\n8\n0\n10\n{x:.1}\n20\n145.0\n11\n{x:.1}\n21\n100.0\n"
        ));
    }
    let mut texts = vec![("名称", 102.0, 136.0, 3.0)];
    texts.extend(cell01);
    texts.extend([
        ("备注", 182.0, 136.0, 3.0),
        ("A区", 102.0, 121.0, 3.0),
        ("120", 142.0, 121.0, 3.0),
        ("下行", 182.0, 117.5, 3.0),
        ("上行", 182.0, 124.0, 3.0),
        ("B区", 102.0, 106.0, 3.0),
        ("80", 142.0, 106.0, 3.0),
        ("右", 201.0, 106.0, 3.0),
        ("左", 182.0, 106.0, 3.0),
    ]);
    for (t, x, y, h) in texts {
        dxf.push_str(&format!(
            "0\nTEXT\n8\n0\n10\n{x:.1}\n20\n{y:.1}\n40\n{h}\n1\n{t}\n"
        ));
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    dxf
}

/// 每个图号单独一张 sheet（文件名用序号，避免非 ASCII 文件名），返回 inspect.title_block。
/// 共同前置：走 PSLG 两格路径（source == "pslg_2cell"，日期谓词为 is_strict_calendar_date，
/// 避开 attrib 路径的宽松日期谓词 is_valid_date_bnf——已知缺陷，与其他来源分叉）且 SCALE 正常提取
fn sheet_title_block(dir: &Path, n: usize, dno: &str) -> Value {
    let v = inspect_dxf(
        dir,
        &format!("sheet_{n}.dxf"),
        &sheet_dxf(dno, "1:50"),
        &["--fields", "title_block"],
    );
    let tb = &v["inspect"]["title_block"];
    assert_eq!(tb["source"].as_str(), Some("pslg_2cell"), "{dno:?}: title_block.source: {tb}");
    assert_eq!(tb["scale"].as_str(), Some("1:50"), "{dno:?}: title_block.scale: {tb}");
    tb.clone()
}

/// title_block.fields_rejected：为空时序列化省略（skip_serializing_if），缺失按空处理
fn rejections(tb: &Value) -> &[Value] {
    let Some(v) = tb.get("fields_rejected") else {
        return &[];
    };
    v.as_array()
        .unwrap_or_else(|| panic!("fields_rejected is not an array: {v}"))
}

/// PSLG 标题栏路径下图号格式校验——拒绝原因经 CLI JSON 的 fields_rejected 上报
/// （{field, value, reason}），drawing_no 为显式 null，原值仍保留在 fields / title_block_raw_cells；
/// 点分/短横图号不被误拒。
/// 不纳入：'2015-03'（YYYY-MM 图号是否应被判为日期，契约未定，刻意不覆盖）、SCALE 的 raw cell（已知缺陷：
/// 含 ':' 的比例值被拆成伪键值对，如 '1:100' → ['1', '100']）、
/// drawing_title 拒绝原因（已知缺陷：被拒时一律报告 sheet_count_boilerplate）、sheet_count_boilerplate
/// （依赖 domains 词表）
#[test]
fn title_drawing_no_rejections_reported() {
    let tmp = hermetic_tempdir();
    let accept = ["S1-04", "7.5.2-2", "11-19", "DEC-01"];
    let long_no = "A".repeat(49);
    let reject = [
        ("2022年9月12日", "matches_date_format"),
        ("20220912", "matches_date_format"),
        ("12 Sep 2022", "matches_date_format"),
        ("2022.09.12", "matches_date_format"),
        ("见附图", "no_identifier_alnum"),
        (long_no.as_str(), "too_long"),
    ];
    for (n, dno) in accept.into_iter().enumerate() {
        let tb = sheet_title_block(tmp.path(), n, dno);
        assert_eq!(tb["drawing_no"].as_str(), Some(dno), "{dno:?}: drawing_no: {tb}");
        let rej = rejections(&tb);
        assert!(rej.is_empty(), "{dno:?}: fields_rejected must be omitted or empty: {rej:?}");
    }
    for (n, (dno, reason)) in reject.into_iter().enumerate() {
        let tb = sheet_title_block(tmp.path(), accept.len() + n, dno);
        assert_eq!(
            tb.get("drawing_no"),
            Some(&Value::Null),
            "{dno:?}: drawing_no must be an explicit null (key present): {tb}"
        );
        let rej = rejections(&tb);
        assert!(
            rej.iter()
                .any(|r| r["field"] == "drawing_no" && r["value"] == dno && r["reason"] == reason),
            "missing rejection {{field:drawing_no, value:{dno}, reason:{reason}}} in {rej:?}"
        );
        assert_eq!(
            tb["fields"]["DWG NO"].as_str(),
            Some(dno),
            "{dno:?}: fields[\"DWG NO\"] must keep the raw value: {tb}"
        );
        let raw = tb["title_block_raw_cells"]
            .as_array()
            .unwrap_or_else(|| panic!("{dno:?}: title_block_raw_cells missing: {tb}"));
        assert!(
            raw.contains(&json!(["DWG NO", dno])),
            "{dno:?}: title_block_raw_cells lacks [\"DWG NO\", value]: {raw:?}"
        );
    }
}

/// 线网表格单元内多段文本按视觉阅读顺序拼接——同行 x 升序、两行按 y 降序以空格连接、
/// 'm' 后缩小抬高的 '2'/'3' 拼成 m²/m³；单元文本故意逆序写入，证明顺序来自几何而非文件顺序。
/// 表格无嵌套/重叠单元（已知缺陷：嵌套/重叠单元的文本归属依赖 HashMap 迭代顺序，跨进程不确定）。
/// 已知缺陷：单个 TEXT '面积 m' 后接缩小抬高的 '2' 时，上标判定以前一段文字的起点计距离，输出 '面积 m 2'
/// 而非 '面积 m²'，修复前不对该形态断言
#[test]
fn grid_cell_text_join_superscript_and_lines() {
    let tmp = hermetic_tempdir();
    // cell01 逆序写入：抬高缩小的 '2' 最先、'面积' 最后
    let area = grid_dxf([
        ("2", 151.4, 137.0, 2.1),
        ("m", 149.0, 136.0, 3.0),
        ("面积", 142.0, 136.0, 3.0),
    ]);
    let v = inspect_dxf(tmp.path(), "grid.dxf", &area, &[]);
    let ins = &v["inspect"];
    assert_eq!(
        ins["grid_tables_total"].as_u64(),
        Some(1),
        "grid_tables_total: {}",
        ins["grid_tables_total"]
    );
    let gt = &ins["grid_tables"][0];
    assert_eq!(gt["source"].as_str(), Some("line_grid"), "source: {gt}");
    assert_eq!(gt["row_count"].as_u64(), Some(3), "row_count: {gt}");
    assert_eq!(gt["col_count"].as_u64(), Some(3), "col_count: {gt}");
    // 线网端点为精确坐标，bbox 只经 min/max；容差取 1e-9 × 表格对角线（尺度相对）
    let want = [100.0, 100.0, 220.0, 145.0];
    let tol = 1e-9 * f64::hypot(want[2] - want[0], want[3] - want[1]);
    let bbox: Vec<f64> = gt["bbox"]
        .as_array()
        .unwrap_or_else(|| panic!("grid table bbox missing: {gt}"))
        .iter()
        .map(|c| c.as_f64().unwrap_or_else(|| panic!("bbox component not a number: {c}")))
        .collect();
    assert!(
        bbox.len() == 4 && bbox.iter().zip(want).all(|(a, b)| (a - b).abs() <= tol),
        "grid table bbox {bbox:?} != {want:?} (tol {tol:e})"
    );
    assert_eq!(
        gt["grid"],
        json!([
            ["名称", "面积 m²", "备注"],
            ["A区", "120", "上行 下行"],
            ["B区", "80", "左 右"]
        ]),
        "grid cell text join"
    );

    let volume = grid_dxf([
        ("3", 151.4, 137.0, 2.1),
        ("m", 149.0, 136.0, 3.0),
        ("体积", 142.0, 136.0, 3.0),
    ]);
    let v3 = inspect_dxf(tmp.path(), "grid_m3.dxf", &volume, &[]);
    assert_eq!(
        v3["inspect"]["grid_tables"][0]["grid"][0][1].as_str(),
        Some("体积 m³"),
        "m³ superscript join: {}",
        v3["inspect"]["grid_tables"]
    );
}

/// #55：标题栏底部五行，日期是左上对齐 MTEXT，其余为独立 TEXT。
fn title_fields_dxf(width: f64, revision: (&str, &str), size: (&str, &str)) -> String {
    let mut dxf = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
    );
    let mut line = |x0, y0, x1, y1| {
        dxf.push_str(&format!(
            "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n11\n{x1}\n21\n{y1}\n"
        ));
    };
    line(0, 0, 841, 0);
    line(841, 0, 841, 594);
    line(841, 594, 0, 594);
    line(0, 594, 0, 0);
    for x in [771, 801, 831] {
        line(x, 0, x, 40);
    }
    for y in [8, 16, 24, 32, 40] {
        line(771, y, 831, y);
    }
    for (label, value, y) in [
        ("DATE", "", 35),
        ("SCALE", "1:1000", 27),
        (size.0, size.1, 19),
        (revision.0, revision.1, 11),
        ("DRAWING No.", "E-12", 3),
    ] {
        for (x, text) in [(773, label), (803, value)] {
            if !text.is_empty() {
                dxf.push_str(&format!("0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n40\n2.6\n1\n{text}\n"));
            }
        }
    }
    dxf.push_str(&format!(
        "0\nMTEXT\n8\n0\n10\n803\n20\n37.9\n40\n2.63\n41\n{width}\n71\n1\n1\n31-10-2026\n"
    ));
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    dxf
}

#[test]
fn title_cells_keep_compound_labels_and_narrow_date() {
    let tmp = hermetic_tempdir();
    for width in [1.8, 20.0, 0.0] {
        let dxf = title_fields_dxf(width, ("REVISION No.", "A"), ("SHEET SIZE", "A1"));
        let v = inspect_dxf(tmp.path(), &format!("title_{width}.dxf"), &dxf, &[]);
        let tb = &v["inspect"]["title_block"];
        assert_eq!(tb["source"], "pslg_2cell", "{tb}");
        assert_eq!(tb["date"], "31-10-2026", "{tb}");
        assert_eq!(tb["scale"], "1:1000", "{tb}");
        assert_eq!(tb["drawing_no"], "E-12", "{tb}");
        assert_eq!(tb["fields"]["REVISION"], "A", "{tb}");
        assert_eq!(tb["fields"]["SIZE"], "A1", "{tb}");
        assert!(tb["fields"].get("SHEET").is_none(), "{tb}");
    }
}

#[test]
fn title_aliases_do_not_consume_nearby_labels_or_inline_values() {
    let tmp = hermetic_tempdir();
    let dxf = title_fields_dxf(20.0, ("REVISION No.", "SHEET SIZE"), ("Sheet Size:", ""));
    let v = inspect_dxf(tmp.path(), "empty.dxf", &dxf, &[]);
    let fields = &v["inspect"]["title_block"]["fields"];
    assert_eq!(fields["SCALE"], "1:1000", "{fields}");
    for key in ["REVISION", "SIZE", "SHEET"] {
        assert!(fields.get(key).is_none(), "{fields}");
    }

    let dxf = title_fields_dxf(20.0, ("Revision No.: B", ""), ("SHEET SIZE: A2", ""));
    let v = inspect_dxf(tmp.path(), "inline.dxf", &dxf, &[]);
    let fields = &v["inspect"]["title_block"]["fields"];
    assert_eq!(fields["REVISION"], "B", "{fields}");
    assert_eq!(fields["SIZE"], "A2", "{fields}");
}

/// 线框标题栏 + 上方修订记录表（列头 `No. | Description | Date`）—— #55。
/// 表头行在拓扑上形同 短标签→值 相邻，但两格下方都是本列数据行，绝不能进入 fields。
fn wireframe_tb_with_revision_table_dxf() -> String {
    let mut dxf = String::from(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n",
    );
    // 外框 420×297
    let mut lines: Vec<(f64, f64, f64, f64)> = vec![
        (0.0, 0.0, 420.0, 0.0),
        (420.0, 0.0, 420.0, 297.0),
        (420.0, 297.0, 0.0, 297.0),
        (0.0, 297.0, 0.0, 0.0),
    ];
    // 标题栏横线 y=0..48 与修订表横线 y=48..80（共享 y=48）
    for y in [0.0, 8.0, 16.0, 24.0, 32.0, 40.0, 48.0, 56.0, 64.0, 72.0, 80.0] {
        lines.push((250.0, y, 420.0, y));
    }
    // 标题栏列线（y 0..48）
    for x in [250.0, 290.0, 330.0, 370.0, 420.0] {
        lines.push((x, 0.0, x, 48.0));
    }
    // 修订表列线（y 48..80）
    for x in [250.0, 270.0, 370.0, 420.0] {
        lines.push((x, 48.0, x, 80.0));
    }
    for (x0, y0, x1, y1) in lines {
        dxf.push_str(&format!(
            "0\nLINE\n8\n0\n10\n{x0}\n20\n{y0}\n30\n0\n11\n{x1}\n21\n{y1}\n31\n0\n"
        ));
    }
    let texts = [
        (252.0, 18.0, "SCALE"),
        (292.0, 18.0, "1:100"),
        (252.0, 10.0, "DATE"),
        (292.0, 10.0, "12-05-2024"),
        (252.0, 26.0, "REV"),
        (292.0, 26.0, "A"),
        (332.0, 26.0, "DWG NO"),
        (372.0, 26.0, "A-101"),
        (252.0, 34.0, "TITLE"),
        (292.0, 34.0, "GROUND FLOOR PLAN"),
        // 修订表表头行
        (252.0, 74.0, "No."),
        (272.0, 74.0, "Description"),
        (372.0, 74.0, "Date"),
        // 修订表数据行
        (252.0, 66.0, "A"),
        (272.0, 66.0, "ISSUED FOR REVIEW"),
        (372.0, 66.0, "12-05-2024"),
        (252.0, 58.0, "B"),
        (272.0, 58.0, "ISSUED FOR CONSTRUCTION"),
        (372.0, 58.0, "20-06-2024"),
    ];
    for (x, y, txt) in texts {
        dxf.push_str(&format!(
            "0\nTEXT\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n40\n2.5\n50\n0\n1\n{txt}\n"
        ));
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    dxf
}

#[test]
fn revision_table_header_row_not_extracted_as_fields() {
    let tmp = hermetic_tempdir();
    let v = inspect_dxf(
        tmp.path(),
        "tb_rev.dxf",
        &wireframe_tb_with_revision_table_dxf(),
        &[],
    );
    let tb = &v["inspect"]["title_block"];
    let fields = tb["fields"]
        .as_object()
        .unwrap_or_else(|| panic!("title_block.fields missing: {tb}"));
    // 修复前：fields 含 "No": "Description" 垃圾对（列头被拓扑配对吞入）
    for (k, val) in fields {
        assert_ne!(
            val.as_str(),
            Some("Description"),
            "revision-table header leaked into fields as {k:?}=Description: {fields:?}"
        );
    }
    assert!(
        !fields.contains_key("No"),
        "header abbreviation key 'No' must not be a field: {fields:?}"
    );
    // 正向断言：真正的标签-值对不受影响
    assert_eq!(fields.get("SCALE").and_then(|s| s.as_str()), Some("1:100"));
    assert_eq!(
        fields.get("DATE").and_then(|s| s.as_str()),
        Some("12-05-2024")
    );
    assert_eq!(fields.get("REV").and_then(|s| s.as_str()), Some("A"));
    assert_eq!(
        tb["drawing_no"].as_str(),
        Some("A-101"),
        "drawing_no: {tb}"
    );
}
