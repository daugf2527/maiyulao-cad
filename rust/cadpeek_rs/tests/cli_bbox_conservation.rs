#![cfg(feature = "cli")]
//! 跨管线取景 bbox 守恒、公开样本 JPEG 渲染冒烟、OCS 镜像凸度多段线精确 bbox —— CLI 黑盒测试
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Output;

pub mod support;
use support::{hermetic_cmd, hermetic_tempdir, path_str};

fn run(args: &[&str]) -> Output {
    hermetic_cmd()
        .args(args)
        .output()
        .expect("spawn maiyulao-cad")
}

fn run_json(args: &[&str]) -> Value {
    let out = run(args);
    assert!(
        out.status.success(),
        "maiyulao-cad {args:?} failed with {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("stdout of {args:?} is not JSON: {e}"))
}

fn public_fixture(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/public_dwgs")
        .join(rel)
}

/// 先复制进 TempDir 再以绝对路径调用（输入保护：除 annotate 外，写文件的命令不检查输出路径是否就是
/// 输入文件，误用时会静默覆盖源图纸）；保留相对子目录，xref_office 三件因此位于同一目录
fn stage(tmp: &Path, rel: &str) -> PathBuf {
    let dst = tmp.join(rel);
    std::fs::create_dir_all(dst.parent().expect("staged path has a parent"))
        .expect("create staging dir");
    std::fs::copy(public_fixture(rel), &dst).unwrap_or_else(|e| panic!("stage {rel}: {e}"));
    dst
}

/// 输出只写 TempDir：<tmp>/<stem>.<ext>（扩展名决定格式，不用 .png）
fn out_file(tmp: &Path, src: &Path, ext: &str) -> PathBuf {
    let stem = src
        .file_stem()
        .and_then(|s| s.to_str())
        .expect("utf-8 file stem");
    tmp.join(format!("{stem}.{ext}"))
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

/// 非空公开样本（根目录 10 个 + xref_office 3 个）；大体量的 canteen.dwg 见 CANTEEN，单独成测
const NON_EMPTY: [&str; 13] = [
    "architectural_example-imperial.dwg",
    "blocks_and_tables_-_metric.dwg",
    "lineweights.dwg",
    "map-of-uae.dwg",
    "mechanical_example-imperial.dwg",
    "plot_screening_and_fill_patterns.dwg",
    "sample_AC1014.dwg",
    "sample_AC1015.dwg",
    "sample_AC1018.dwg",
    "title_block-iso.dwg",
    "xref_office/Landscaping_REV1.dwg",
    "xref_office/new-office-layout-with-xref.dwg",
    "xref_office/title-block.dwg",
];
/// 唯一的大体量模型空间公开样本（debug 构建下 inspect + jpg + pdf 三条命令合计约 6.5 s）
const CANTEEN: &str = "canteen.dwg";
/// 空图：不参与守恒（已知缺陷：空图 render 返回伪造的 bbox [0,0,100,100] 且 ok = true，而 inspect.bbox
/// 为 null），只做不崩溃检查
const EMPTY_SAMPLE: &str = "ACadSharp_geoloc.dwg";

const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];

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

/// inspect --json 的 inspect.bbox 对象 → [xmin, ymin, xmax, ymax]
fn inspect_bbox4(v: &Value) -> [f64; 4] {
    let b = &v["inspect"]["bbox"];
    ["xmin", "ymin", "xmax", "ymax"].map(|k| {
        b[k].as_f64()
            .unwrap_or_else(|| panic!("inspect.bbox.{k} missing: {b}"))
    })
}

/// query 结果中按 handle_hex 取实体 bbox
fn handle_bbox(q: &Value, handle: &str) -> [f64; 4] {
    let ents = q["entities"]
        .as_array()
        .unwrap_or_else(|| panic!("query.entities missing: {q}"));
    let e = ents
        .iter()
        .find(|e| e["handle_hex"].as_str() == Some(handle))
        .unwrap_or_else(|| panic!("handle {handle} not in query result: {q}"));
    bbox4(&e["bbox"])
}

/// bbox 的 max(宽, 高)，作为尺度相对容差的基准
fn span(b: [f64; 4]) -> f64 {
    (b[2] - b[0]).max(b[3] - b[1])
}

fn assert_bbox_close(tag: &str, a: [f64; 4], b: [f64; 4], tol: f64) {
    let close = a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() <= tol);
    assert!(close, "{tag} bbox mismatch: {a:?} vs {b:?} (tol {tol:e})");
}

/// 单个非空样本：inspect.bbox == render(.jpg).bbox == render(.pdf).pages[0].bbox，且三者取同一布局；
/// 同一次 jpg 渲染兼做冒烟检查（ok == true、文件非空、JPEG 魔数）。返回 inspect.active_layout。
/// 三者经同一 2 位小数序列化，容差 1e-9 × 对角线。已知缺陷：smart bbox 的主簇在得分并列时按 HashMap
/// 迭代顺序选取，sheet bbox 可能跨进程变化；所选样本均经多次跨进程运行确认结果稳定。
fn assert_bbox_conservation(tmp: &Path, rel: &str, src: &Path) -> String {
    let src_s = path_str(src);
    let jpg = out_file(tmp, src, "jpg");
    let pdf = out_file(tmp, src, "pdf");
    let ins = run_json(&["inspect", src_s, "--json"]);
    let ren = run_json(&["render", src_s, "-o", path_str(&jpg), "--json"]);
    let doc = run_json(&["render", src_s, "-o", path_str(&pdf), "--json"]);

    assert_eq!(
        ren["ok"].as_bool(),
        Some(true),
        "{rel}: render ok != true: {ren}"
    );
    let bytes = std::fs::read(&jpg).unwrap_or_else(|e| panic!("{rel}: jpg not written: {e}"));
    assert!(!bytes.is_empty(), "{rel}: jpg is empty");
    assert!(
        bytes.starts_with(&JPEG_MAGIC),
        "{rel}: not a JPEG (leading bytes {:02X?})",
        &bytes[..bytes.len().min(3)]
    );

    let b = &ins["inspect"]["bbox"];
    let diag = f64::hypot(
        b["width"]
            .as_f64()
            .unwrap_or_else(|| panic!("{rel}: inspect.bbox.width missing")),
        b["height"]
            .as_f64()
            .unwrap_or_else(|| panic!("{rel}: inspect.bbox.height missing")),
    );
    let tol = 1e-9 * diag;
    let ib = inspect_bbox4(&ins);
    let jb = bbox4(&ren["bbox"]);
    assert_eq!(
        doc["total_pages"].as_u64(),
        Some(1),
        "{rel}: pdf total_pages"
    );
    let pages = doc["pages"]
        .as_array()
        .unwrap_or_else(|| panic!("{rel}: pdf.pages missing"));
    assert_eq!(pages.len(), 1, "{rel}: pdf.pages length");
    let pb = bbox4(&pages[0]["bbox"]);
    assert_bbox_close(&format!("{rel}: inspect vs render"), ib, jb, tol);
    assert_bbox_close(&format!("{rel}: inspect vs pdf"), ib, pb, tol);

    let layout = ins["inspect"]["active_layout"]
        .as_str()
        .unwrap_or_else(|| panic!("{rel}: inspect.active_layout missing"));
    assert_eq!(ren["layout"].as_str(), Some(layout), "{rel}: render layout");
    assert_eq!(
        pages[0]["layout"].as_str(),
        Some(layout),
        "{rel}: pdf page layout"
    );
    layout.to_string()
}

/// 非空公开样本（canteen 除外）逐个做跨管线 bbox 守恒与 jpg 冒烟；至少一个样本须解析到图纸空间布局
#[test]
fn inspect_render_pdf_bbox_agree_on_public_samples() {
    let tmp = hermetic_tempdir();
    // 先全部复制再调用：xref 宿主图依赖同目录的被参照图
    let staged: Vec<PathBuf> = NON_EMPTY.iter().map(|rel| stage(tmp.path(), rel)).collect();
    let mut paperspace_seen = false;
    for (rel, src) in NON_EMPTY.iter().zip(&staged) {
        paperspace_seen |= assert_bbox_conservation(tmp.path(), rel, src) != "Model";
    }
    assert!(
        paperspace_seen,
        "PaperSpace coverage guard: every sample resolved to Model"
    );
}

/// canteen.dwg 的跨管线 bbox 守恒与 jpg 冒烟单独成测，使 harness 能与其余样本并发执行
#[test]
fn canteen_inspect_render_pdf_bbox_agree() {
    let tmp = hermetic_tempdir();
    let src = stage(tmp.path(), CANTEEN);
    assert_bbox_conservation(tmp.path(), CANTEEN, &src);
}

/// 空图 render -o <stem>.jpg 冒烟：只查进程正常结束、无 panic，不断言 ok/bbox。14 个非空公开样本的
/// jpg 冒烟（ok == true、非空、JPEG 魔数）已由上面两个 bbox 守恒测试对同一次渲染断言，这里不再重复渲染
#[test]
fn render_jpg_on_empty_drawing_does_not_crash() {
    let tmp = hermetic_tempdir();
    let empty = stage(tmp.path(), EMPTY_SAMPLE);
    let jpg = out_file(tmp.path(), &empty, "jpg");
    let out = run(&["render", path_str(&empty), "-o", path_str(&jpg), "--json"]);
    // 允许 0 或 1（当前空图返回 exit 0；修复伪造 bbox 后可能改为 exit 1 EMPTY_DRAWING）；信号终止/abort 时 code() 为 None
    assert!(
        matches!(out.status.code(), Some(0) | Some(1)),
        "{EMPTY_SAMPLE}: unexpected exit status {:?}",
        out.status.code()
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("panicked"),
        "{EMPTY_SAMPLE}: render panicked: {stderr}"
    );
}

// OCS 镜像实体：OCS 法向 (0,0,-1) 时 OCS x 映射到世界 -x；A1 为 bulge=+1 半圆（弧在弦下方），
// A2 为 bulge=-1 半圆（弧在弦上方）。handle 显式写出，query 结果按 handle_hex 取。
const OCS_NEG: &str = "\
0\nLWPOLYLINE\n5\nA1\n8\n0\n90\n2\n70\n0\n10\n0.0\n20\n0.0\n42\n1.0\n10\n10.0\n20\n0.0\n210\n0.0\n220\n0.0\n230\n-1.0\n\
0\nLWPOLYLINE\n5\nA2\n8\n0\n90\n2\n70\n0\n10\n20.0\n20\n0.0\n42\n-1.0\n10\n30.0\n20\n0.0\n210\n0.0\n220\n0.0\n230\n-1.0\n";
// 对照：同一 A1，法向 +Z（不镜像）
const OCS_POS: &str = "\
0\nLWPOLYLINE\n5\nA1\n8\n0\n90\n2\n70\n0\n10\n0.0\n20\n0.0\n42\n1.0\n10\n10.0\n20\n0.0\n210\n0.0\n220\n0.0\n230\n1.0\n";

/// OCS 镜像凸度多段线的精确 bbox 在 query/render/pdf/inspect 间一致
/// （合成图刻意不含 INSERT、UCS 与注释性对象，避开三个已知缺陷：可见实体 ≤ 4 时 smart bbox 用块内子框
/// 整体替换并丢弃顶层非 INSERT 实体；UCS 旋转路径下多段线忽略 bulge、bbox 偏小；当前注释比例下不可见的
/// 注释性实体仍计入 render/pdf 的 bbox）
#[test]
fn ocs_mirrored_bulge_polyline_exact_bbox() {
    let tmp = hermetic_tempdir();
    let neg = write_dxf(tmp.path(), "ocs_neg.dxf", OCS_NEG);
    let neg_s = path_str(&neg);
    let union = [-30.0, -5.0, 0.0, 5.0];
    let tol = 1e-9 * span(union);

    let q = run_json(&["query", neg_s, "--limit", "0", "--json"]);
    assert_eq!(q["total"].as_u64(), Some(2), "ocs_neg query total: {q}");
    assert_bbox_close("A1", handle_bbox(&q, "A1"), [-10.0, -5.0, 0.0, 0.0], tol);
    assert_bbox_close("A2", handle_bbox(&q, "A2"), [-30.0, 0.0, -20.0, 5.0], tol);

    let jpg = tmp.path().join("ocs_neg.jpg");
    let ren = run_json(&["render", neg_s, "-o", path_str(&jpg), "--json"]);
    assert_bbox_close("render jpg", bbox4(&ren["bbox"]), union, tol);
    let pdf = tmp.path().join("ocs_neg.pdf");
    let doc = run_json(&["render", neg_s, "-o", path_str(&pdf), "--json"]);
    assert_bbox_close("render pdf", bbox4(&doc["pages"][0]["bbox"]), union, tol);
    let ins = run_json(&["inspect", neg_s, "--json"]);
    assert_bbox_close("inspect", inspect_bbox4(&ins), union, tol);

    let pos = write_dxf(tmp.path(), "ocs_pos.dxf", OCS_POS);
    let qp = run_json(&["query", path_str(&pos), "--limit", "0", "--json"]);
    let a1_pos = [0.0, -5.0, 10.0, 0.0];
    assert_bbox_close("+Z A1", handle_bbox(&qp, "A1"), a1_pos, 1e-9 * span(a1_pos));
}

/// 带 BLOCKS 段的合成图；ucs30 写入 $UCSXDIR = 30°，配合同向文字触发 UCS 旋转取景
fn write_block_dxf(dir: &Path, name: &str, blocks: &[(&str, String)], ents: &str, ucs30: bool) -> PathBuf {
    let ucs = if ucs30 {
        "9\n$UCSXDIR\n10\n0.8660254037844387\n20\n0.5\n30\n0\n"
    } else {
        ""
    };
    let blocks: String = blocks
        .iter()
        .map(|(n, body)| {
            format!("0\nBLOCK\n8\n0\n2\n{n}\n70\n0\n10\n0\n20\n0\n30\n0\n3\n{n}\n1\n\n{body}0\nENDBLK\n8\n0\n")
        })
        .collect();
    let p = dir.join(name);
    std::fs::write(
        &p,
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n{ucs}0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n0\nSECTION\n2\nENTITIES\n{ents}{DXF_TAIL}"
        ),
    )
    .expect("write synthetic block dxf");
    p
}

fn dxf_line(handle: &str, a: [i64; 3], b: [i64; 3]) -> String {
    format!(
        "0\nLINE\n5\n{handle}\n8\n0\n10\n{}\n20\n{}\n30\n{}\n11\n{}\n21\n{}\n31\n{}\n",
        a[0], a[1], a[2], b[0], b[1], b[2]
    )
}

fn dxf_face(handle: &str, invisible: u8) -> String {
    format!(
        "0\n3DFACE\n5\n{handle}\n8\n0\n10\n499950\n20\n200000\n30\n0\n11\n500200\n21\n200000\n31\n0\n\
12\n500200\n22\n200300\n32\n0\n13\n499950\n23\n200300\n33\n0\n70\n{invisible}\n"
    )
}

fn dxf_insert(handle: &str, block: &str, x: i64, y: i64, rot: i64) -> String {
    format!("0\nINSERT\n5\n{handle}\n8\n0\n2\n{block}\n10\n{x}\n20\n{y}\n30\n0\n50\n{rot}\n")
}

/// inspect.bbox == render.bbox，返回该公共 bbox
fn conserved_bbox(src: &Path) -> [f64; 4] {
    let jpg = src.with_extension("jpg");
    let ib = inspect_bbox4(&run_json(&["inspect", path_str(src), "--json"]));
    let ren = run_json(&["render", path_str(src), "-o", path_str(&jpg), "--json"]);
    let tag = format!("{}: inspect vs render", src.display());
    assert_bbox_close(&tag, ib, bbox4(&ren["bbox"]), 1e-9 * span(ib));
    ib
}

/// 位于 (500000, 200000) 附近的真实线段
fn real_line() -> String {
    dxf_line("A1", [500_000, 200_000, 0], [500_120, 200_080, 0])
}

/// INSERT 放置方式：(名称, 模型空间实体, 是否经外层块嵌套)
fn placements() -> [(&'static str, String, bool); 4] {
    [
        ("origin", dxf_insert("B1", "BB", 0, 0, 0), false),
        ("translated", dxf_insert("B1", "BB", 10, -20, 0), false),
        ("rotated", dxf_insert("B1", "BB", 0, 0, 30), false),
        ("nested", dxf_insert("B1", "OUTER", 7, 9, 15), true),
    ]
}

fn placed_block_bbox(tmp: &Path, name: &str, body: String, ents: &str, nested: bool) -> ([f64; 4], PathBuf) {
    let mut blocks = vec![("BB", body)];
    if nested {
        blocks.push(("OUTER", dxf_insert("B2", "BB", 3, 4, 30)));
    }
    let p = write_block_dxf(tmp, &format!("{name}.dxf"), &blocks, ents, false);
    (conserved_bbox(&p), p)
}

/// 块内零点占位 LINE (0,0)-(0,0) 不参与 bbox 累加，但 query 仍列出该实体；
/// 非原点零长度线与一端在原点的正常线段照常计入
#[test]
fn block_degenerate_origin_line_does_not_pull_bbox() {
    let tmp = hermetic_tempdir();
    for (name, ents, nested) in placements() {
        let bbox_with = |tag: &str, extra: String| {
            placed_block_bbox(tmp.path(), &format!("{name}_{tag}"), real_line() + &extra, &ents, nested)
        };
        let (want, _) = bbox_with("ctrl", String::new());
        assert!(want[0] > 100_000.0, "{name}: control bbox must stay far from origin: {want:?}");

        let (got, src) = bbox_with("degen", dxf_line("A2", [0; 3], [0; 3]));
        assert_bbox_close(name, got, want, 1e-9 * span(want));
        let q = run_json(&["query", path_str(&src), "--limit", "0", "--json"]);
        handle_bbox(&q, "A2");

        let far = [500_300, 200_000, 0];
        let (point_line, _) = bbox_with("far_point", dxf_line("A2", far, far));
        assert!(span(point_line) > span(want) + 1.0, "{name}: off-origin zero-length LINE dropped");
        let (from_origin, _) = bbox_with("from_origin", dxf_line("A2", [0; 3], [500_000, 200_000, 0]));
        assert!(span(from_origin) > 100_000.0, "{name}: LINE starting at origin dropped");
    }
}

/// UCS 旋转取景下，顶层零点占位 LINE 同样不参与 bbox 累加。近原点图直接看 bbox；远离原点的图中
/// 孤立的零点框会被 smart bbox 当离群值剔除，污染只体现在 extents_bbox 与 bbox_outliers_excluded
#[test]
fn top_level_degenerate_origin_line_is_filtered_under_rotated_ucs() {
    let tmp = hermetic_tempdir();
    for (x0, y0) in [(60, 40), (500_000, 200_000)] {
        let mut ents = String::new();
        for i in 0..4 {
            let x = x0 + i * 10;
            ents += &dxf_line(&format!("A{i}"), [x, y0, 0], [x + 5, y0 + 40, 0]);
            ents += &format!(
                "0\nTEXT\n5\nC{i}\n8\n0\n10\n{}\n20\n{y0}\n30\n0\n40\n2.5\n1\nT{i}\n50\n30\n",
                x0 + i * 12
            );
        }
        let framing = |name: &str, ents: &str| {
            let src = write_block_dxf(tmp.path(), &format!("{name}_{x0}.dxf"), &[], ents, true);
            conserved_bbox(&src);
            let ins = run_json(&["inspect", path_str(&src), "--json"])["inspect"].take();
            assert_eq!(ins["ucs_deg"].as_f64(), Some(30.0), "fixture must trigger UCS rotation");
            let keys = ["bbox", "extents_bbox", "bbox_outliers_excluded"];
            (keys.map(|k| ins[k].clone()), src)
        };
        let (want, _) = framing("ucs_ctrl", &ents);
        ents += &dxf_line("AF", [0; 3], [0; 3]);
        let (got, src) = framing("ucs_degen", &ents);
        assert_eq!(got, want, "origin placeholder leaked into UCS framing at ({x0}, {y0})");
        let q = run_json(&["query", path_str(&src), "--limit", "0", "--json"]);
        handle_bbox(&q, "AF");
    }
}

/// 宿主图：块 CX 外部参照同目录的 child，按 ents 放置
fn write_xref_host(dir: &Path, name: &str, child: &str, ents: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(
        &p,
        format!(
            "0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n0\nBLOCK\n8\n0\n2\nCX\n70\n4\n10\n0\n20\n0\n30\n0\n3\nCX\n1\n{child}\n\
0\nENDBLK\n8\n0\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n{ents}{DXF_TAIL}"
        ),
    )
    .expect("write synthetic xref host dxf");
    p
}

/// 参照图模型空间为 body 时宿主图的取景字段；nested 时经中间参照图再套一层。
/// 孤立的零点框可能被 smart bbox 当离群值剔除，故同时取 extents_bbox 与 bbox_outliers_excluded
fn xref_framing(tmp: &Path, name: &str, body: &str, ents: &str, nested: bool) -> ([f64; 4], [Value; 3]) {
    let mut child = format!("{name}_child.dxf");
    write_dxf(tmp, &child, body);
    if nested {
        let mid = format!("{name}_mid.dxf");
        write_xref_host(tmp, &mid, &child, &dxf_insert("B2", "CX", 3, 4, 30));
        child = mid;
    }
    let host = write_xref_host(tmp, &format!("{name}_host.dxf"), &child, ents);
    let bbox = conserved_bbox(&host);
    let ins = run_json(&["inspect", path_str(&host), "--json"])["inspect"].take();
    (bbox, ["bbox", "extents_bbox", "bbox_outliers_excluded"].map(|k| ins[k].clone()))
}

/// XREF 模型空间内的零点占位 LINE 不参与宿主图取景（含平移、旋转、嵌套参照）；
/// 平面视图下投影为一点的原点竖直线同理
#[test]
fn xref_degenerate_origin_line_does_not_pull_bbox() {
    let tmp = hermetic_tempdir();
    let several = |x0: i64, y0: i64| -> String {
        (0..4)
            .map(|i| dxf_line(&format!("A{i}"), [x0 + i * 10, y0, 0], [x0 + i * 10 + 5, y0 + 40, 0]))
            .collect()
    };
    for (tag, real) in [
        ("far_single", real_line()),
        ("far", several(500_000, 200_000)),
        ("near", several(60, 40)),
    ] {
        for (name, ents, nested) in [
            ("origin", dxf_insert("B1", "CX", 0, 0, 0), false),
            ("placed", dxf_insert("B1", "CX", 10, -20, 30), false),
            ("nested", dxf_insert("B1", "CX", 7, 9, 15), true),
        ] {
            let framing = |kind: &str, extra: String| {
                let file = format!("{tag}_{name}_{kind}");
                xref_framing(tmp.path(), &file, &(real.clone() + &extra), &ents, nested).1
            };
            let want = framing("ctrl", String::new());
            for (kind, end) in [("zero", [0; 3]), ("vertical", [0, 0, 100])] {
                let got = framing(kind, dxf_line("AF", [0; 3], end));
                assert_eq!(got, want, "{tag}/{name}: {kind} origin LINE leaked into XREF framing");
            }
        }
    }
}

/// 负例：XREF 内非占位的 LINE 照常计入取景，判定只看实体自身坐标
#[test]
fn xref_non_placeholder_lines_still_extend_bbox() {
    let tmp = hermetic_tempdir();
    let bbox_with = |name: &str, extra: String, ents: &str| {
        xref_framing(tmp.path(), name, &(real_line() + &extra), ents, false).0
    };
    let far = [500_300, 200_000, 0];
    let at_origin = dxf_insert("B1", "CX", 0, 0, 0);

    let off_origin = bbox_with("off_origin", dxf_line("AF", far, far), &at_origin);
    assert_bbox_close("off-origin zero-length LINE", off_origin, [5e5, 2e5, 500_300.0, 200_080.0], 1e-6);

    let from_origin = bbox_with("from_origin", dxf_line("AF", [0; 3], [500_000, 200_000, 0]), &at_origin);
    assert_bbox_close("LINE starting at origin", from_origin, [0.0, 0.0, 500_120.0, 200_080.0], 1e-6);

    // 自身坐标远离原点，仅因 INSERT 平移才落到宿主原点：不是占位线
    let moved = dxf_insert("B1", "CX", -500_300, -200_000, 0);
    let on_host_origin = bbox_with("on_host_origin", dxf_line("AF", far, far), &moved);
    assert_bbox_close("LINE placed on host origin", on_host_origin, [-300.0, 0.0, 0.0, 80.0], 1e-6);

    // 倾斜 INSERT（法向 -Y）把子图 Z 轴投影到平面内，原点竖直线是真实线段
    let tilted = at_origin + "210\n0\n220\n-1\n230\n0\n";
    let vertical = bbox_with("tilted", dxf_line("AF", [0; 3], [0, 0, 100]), &tilted);
    assert_bbox_close("vertical LINE under tilted INSERT", vertical, [0.0, -100.0, 500_120.0, 0.0], 1e-6);
}

/// 3DFACE 的 bbox 恒按 4 个角点计算，与不可见边标志无关；顶层与块内 inspect / render 一致
#[test]
fn face3d_bbox_ignores_invisible_edge_flags() {
    let tmp = hermetic_tempdir();
    let mut boxes = Vec::new();
    for flags in [0u8, 0b0110, 0b1111] {
        let body = real_line() + &dxf_face("AF", flags);
        let top = write_block_dxf(tmp.path(), &format!("face_top_{flags}.dxf"), &[], &body, false);
        let top_bbox = conserved_bbox(&top);
        let face = [499_950.0, 200_000.0, 500_200.0, 200_300.0];
        assert_bbox_close("top-level 3DFACE", top_bbox, face, 1e-9 * span(face));

        let mut per_flag = Vec::new();
        for (name, ents, nested) in placements() {
            let tag = format!("face_{name}_{flags}");
            per_flag.push(placed_block_bbox(tmp.path(), &tag, body.clone(), &ents, nested).0);
        }
        assert_bbox_close("3DFACE in block", per_flag[0], face, 1e-9 * span(face));
        boxes.push(per_flag);
    }
    for other in &boxes[1..] {
        for (a, b) in boxes[0].iter().zip(other) {
            assert_bbox_close("3DFACE flags", *a, *b, 1e-9 * span(*a));
        }
    }
}

/// #243 P0-3: 2D-only drawings must not silently write an empty (~388 B, 0-tri) GLB.
#[test]
fn glb_export_of_2d_only_drawing_is_explicit() {
    let tmp = hermetic_tempdir();
    let src = write_dxf(
        tmp.path(),
        "plan2d.dxf",
        "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1000\n21\n800\n31\n0\n",
    );
    let out = tmp.path().join("plan2d.glb");
    let out_s = path_str(&out);

    let text = run(&["render", path_str(&src), "-o", &out_s]);
    assert!(!text.status.success(), "2D-only GLB export must fail in text mode");
    assert!(
        String::from_utf8_lossy(&text.stderr).contains("EmptyGlbExport"),
        "expected EmptyGlbExport message: {}",
        String::from_utf8_lossy(&text.stderr)
    );
    assert!(!out.exists(), "empty GLB must not be written in text mode");

    let json_out = run(&["render", path_str(&src), "-o", &out_s, "--json"]);
    assert!(
        !json_out.status.success(),
        "2D-only GLB export must exit non-zero in --json mode"
    );
    let json: Value = serde_json::from_slice(&json_out.stdout)
        .unwrap_or_else(|e| panic!("stdout of --json GLB export is not JSON: {e}"));
    assert_eq!(json["ok"], false, "2D-only GLB export must report ok=false: {json}");
    assert_eq!(json["error_code"], "INVALID_ARGS", "expected canonical error_code: {json}");
    assert!(
        json["message"]
            .as_str()
            .is_some_and(|e| e.contains("EmptyGlbExport")),
        "expected explicit error in JSON: {json}"
    );
    assert!(!out.exists(), "empty GLB must not be written in --json mode");
}

/// REGION body placement applies once: the sheet row stays at its model position (#280).
#[test]
fn region_row_keeps_its_body_placement() {
    let tmp = hermetic_tempdir();
    let src = stage(tmp.path(), "sample_AC1018.dwg");
    let q = run_json(&["query", path_str(&src), "--type", "REGION", "--json"]);
    let rows = q["entities"].as_array().expect("query.entities");
    assert!(!rows.is_empty(), "sample REGION rows missing: {q}");
    let union = rows.iter().map(|e| bbox4(&e["bbox"])).reduce(|a, b| {
        [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
    });
    let expected = [21.772069826395153, -223.79081030579778, 28.199438729025417, -217.0092253777116];
    assert_bbox_close("REGION D69", union.unwrap(), expected, 1e-9 * span(expected));
}
