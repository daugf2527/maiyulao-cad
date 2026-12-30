//! aec 虚拟房间（extract_virtual_rooms_rs / extract_virtual_rooms_from_doc，auto_rotate=true
//! 路径）在整体平移、旋转与 $UCSXDIR 自动回正下的 metamorphic 不变性，以及 JSON 字节级确定性（进程内 pub API）。
//! 合成 ASCII DXF 复用 aec_rooms.rs mod tests 两个单测的几何：簇1 = OFFICE（核心筒子面 + S-COL 4-LINE 柱
//! 岛屿扣除）与 STORAGE（核心筒内面）；簇2 = 整体偏移 (12000,2000) 的开口门洞 BEDROOM（门垛 + 门扇 + 门弧）。
//! 簇2 不得改回 (12000,0)：其墙线会与办公区墙线共线，算法会在 2 m 间隙插入跨簇 virtual_bridge。
//! 每个测试独立 TempDir 与文件名（文档缓存按路径缓存）；不修改进程环境变量。
//! 避开以下已知缺陷，修复前不对其断言：单位为启发式推断时仍输出确定的 area_m2（不断言 area_m2 /
//! virtual_rooms_total_area_m2）；vertices / perimeter_cad 为毛轮廓而 area_cad 为扣除岛屿后的净面积（不断言
//! vertices 与 perimeter_cad 绝对值）；含岛屿 / 子面房间的 centroid 取 overlay 外壳内点而忽略洞，可能落在
//! 被扣除区域内（平移 / 旋转映射只对无岛屿房间断言 centroid；UCS 回正后对全部房间只断言帧恒等，
//! 不涉及含洞房间 centroid 的取值）；忽略多段线 bulge 与 ARC 墙线（墙线全为直线、无弧墙）；
//! 未确认为墙的 LINE 小面会被当作岛屿扣除（柱放在显式柱图层）；开口块名子串匹配过宽时整块墙线被重定为
//! DOOR 图层（不用 INSERT）；忽略 OCS / extrusion（不用 extrusion）。
use _rust_core::domains::aec_rooms::{
    extract_virtual_rooms_from_doc, extract_virtual_rooms_rs, VirtualRoom, VirtualRoomsReport,
};
use _rust_core::load_cad_doc;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// 进程内调用直接读取本测试进程的环境变量（如 CADPEEK_NODING_BUDGET_MS、CADPEEK_DOC_CACHE_MB、
/// CADPEEK_TRACE_JSONL、MAIYULAO_CAD_MAX_EXPANDED），它们会改变结果或把文件写到临时目录之外。
/// 测试不修改进程环境，只做只读前置检查。CADPEEK_GIT_HEAD / CADPEEK_SRC_HASH / CADPEEK_BUILD_ID
/// 除外：它们由 build.rs 经 cargo:rustc-env 注入，cargo test 运行测试时也会带入进程环境，生产代码
/// 只在编译期用 env! 读取。
fn assert_no_cadpeek_env() {
    const BUILD_ENV: [&str; 3] = ["CADPEEK_GIT_HEAD", "CADPEEK_SRC_HASH", "CADPEEK_BUILD_ID"];
    let set: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .filter(|k| k.starts_with("CADPEEK_") || k.starts_with("MAIYULAO_"))
        .filter(|k| !BUILD_ENV.contains(&k.as_str()))
        .collect();
    assert!(
        set.is_empty(),
        "进程内测试要求环境中没有 CADPEEK_*/MAIYULAO_* 变量，请在未设置这些变量的环境中运行：{set:?}"
    );
}

/// 相似变换 p' = (x*c - y*s + tx, x*s + y*c + ty)；rot_deg 同步写入 TEXT 50 与 ARC 50/51；
/// ucs 为 Some 时 HEADER 追加 $UCSXDIR。
#[derive(Clone, Copy)]
struct Xf {
    tx: f64,
    ty: f64,
    c: f64,
    s: f64,
    rot_deg: f64,
    ucs: Option<(f64, f64)>,
}

const IDENT: Xf = Xf {
    tx: 0.0,
    ty: 0.0,
    c: 1.0,
    s: 0.0,
    rot_deg: 0.0,
    ucs: None,
};

/// cos 30° 的精确表达（不用 to_radians().cos()，避免实现差异）。
fn c30() -> f64 {
    3.0_f64.sqrt() / 2.0
}

impl Xf {
    fn pt(&self, x: f64, y: f64) -> (f64, f64) {
        (x * self.c - y * self.s + self.tx, x * self.s + y * self.c + self.ty)
    }
}

fn rot(p: [f64; 2], c: f64, s: f64) -> [f64; 2] {
    [p[0] * c - p[1] * s, p[0] * s + p[1] * c]
}

fn lwpoly(out: &mut String, xf: &Xf, layer: &str, closed: bool, pts: &[(f64, f64)]) {
    write!(out, "0\nLWPOLYLINE\n8\n{layer}\n90\n{}\n70\n{}\n", pts.len(), u8::from(closed)).unwrap();
    for &(x, y) in pts {
        let (px, py) = xf.pt(x, y);
        write!(out, "10\n{px}\n20\n{py}\n").unwrap();
    }
}

fn line(out: &mut String, xf: &Xf, layer: &str, a: (f64, f64), b: (f64, f64)) {
    let ((ax, ay), (bx, by)) = (xf.pt(a.0, a.1), xf.pt(b.0, b.1));
    write!(out, "0\nLINE\n8\n{layer}\n10\n{ax}\n20\n{ay}\n30\n0\n11\n{bx}\n21\n{by}\n31\n0\n").unwrap();
}

/// DOOR 层 90° 门弧：半径不变，起止角 0°/90° 同步加 rot_deg。
fn door_arc(out: &mut String, xf: &Xf, center: (f64, f64), r: f64) {
    let (cx, cy) = xf.pt(center.0, center.1);
    let (a0, a1) = (xf.rot_deg, 90.0 + xf.rot_deg);
    write!(out, "0\nARC\n8\nDOOR\n10\n{cx}\n20\n{cy}\n30\n0\n40\n{r}\n50\n{a0}\n51\n{a1}\n").unwrap();
}

/// 0 层默认对齐 TEXT（无 72/73），高度不变，旋转 = rot_deg。
fn text(out: &mut String, xf: &Xf, at: (f64, f64), h: f64, value: &str) {
    let ((px, py), rd) = (xf.pt(at.0, at.1), xf.rot_deg);
    write!(out, "0\nTEXT\n8\n0\n10\n{px}\n20\n{py}\n30\n0\n40\n{h}\n1\n{value}\n50\n{rd}\n").unwrap();
}

fn rooms_dxf(xf: Xf) -> String {
    let mut e = String::new();
    // 簇1：10 m × 10 m 办公区双线墙 + 不相连核心筒（外 3.4 m、内 3 m）+ S-COL 4 条 LINE 围成 600 mm 柱。
    lwpoly(&mut e, &xf, "WALL", true, &[(0.0, 0.0), (10000.0, 0.0), (10000.0, 10000.0), (0.0, 10000.0)]);
    lwpoly(
        &mut e,
        &xf,
        "WALL",
        true,
        &[(-200.0, -200.0), (10200.0, -200.0), (10200.0, 10200.0), (-200.0, 10200.0)],
    );
    lwpoly(&mut e, &xf, "WALL", true, &[(3300.0, 3300.0), (6700.0, 3300.0), (6700.0, 6700.0), (3300.0, 6700.0)]);
    lwpoly(&mut e, &xf, "WALL", true, &[(3500.0, 3500.0), (6500.0, 3500.0), (6500.0, 6500.0), (3500.0, 6500.0)]);
    for (a, b) in [
        ((1000.0, 1000.0), (1600.0, 1000.0)),
        ((1600.0, 1000.0), (1600.0, 1600.0)),
        ((1600.0, 1600.0), (1000.0, 1600.0)),
        ((1000.0, 1600.0), (1000.0, 1000.0)),
    ] {
        line(&mut e, &xf, "S-COL", a, b);
    }
    text(&mut e, &xf, (1500.0, 8000.0), 250.0, "OFFICE");
    text(&mut e, &xf, (4500.0, 4800.0), 250.0, "STORAGE");
    // 簇2：4 m × 3 m 卧室，200 mm 双线墙在 [1500, 2400] 处开 900 mm 门洞（门垛 + 门扇 + 门弧佐证）。
    let (ox, oy) = (12000.0, 2000.0);
    lwpoly(
        &mut e,
        &xf,
        "WALL",
        false,
        &[
            (ox + 1500.0, oy),
            (ox, oy),
            (ox, oy + 3000.0),
            (ox + 4000.0, oy + 3000.0),
            (ox + 4000.0, oy),
            (ox + 2400.0, oy),
        ],
    );
    lwpoly(
        &mut e,
        &xf,
        "WALL",
        false,
        &[
            (ox + 1500.0, oy - 200.0),
            (ox - 200.0, oy - 200.0),
            (ox - 200.0, oy + 3200.0),
            (ox + 4200.0, oy + 3200.0),
            (ox + 4200.0, oy - 200.0),
            (ox + 2400.0, oy - 200.0),
        ],
    );
    line(&mut e, &xf, "WALL", (ox + 1500.0, oy - 200.0), (ox + 1500.0, oy));
    line(&mut e, &xf, "WALL", (ox + 2400.0, oy - 200.0), (ox + 2400.0, oy));
    line(&mut e, &xf, "DOOR", (ox + 1500.0, oy), (ox + 1500.0, oy + 900.0));
    door_arc(&mut e, &xf, (ox + 1500.0, oy), 900.0);
    text(&mut e, &xf, (ox + 1800.0, oy + 1500.0), 180.0, "BEDROOM");

    let mut hdr = String::from("0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n");
    if let Some((ux, uy)) = xf.ucs {
        write!(hdr, "9\n$UCSXDIR\n10\n{ux}\n20\n{uy}\n30\n0\n").unwrap();
    }
    format!("{hdr}0\nENDSEC\n0\nSECTION\n2\nENTITIES\n{e}0\nENDSEC\n0\nEOF\n")
}

fn write_variant(dir: &TempDir, stem: &str, xf: Xf) -> PathBuf {
    let p = dir.path().join(format!("{stem}.dxf"));
    std::fs::write(&p, rooms_dxf(xf)).expect("write synthetic DXF");
    p
}

fn extract(p: &Path, auto_rotate: bool) -> VirtualRoomsReport {
    let s = p.to_str().expect("utf-8 temp path");
    extract_virtual_rooms_rs(s, "Model", auto_rotate, None)
        .unwrap_or_else(|e| panic!("extract_virtual_rooms_rs({s}) failed: {e}"))
}

/// 实现按 net_area 降序 + centroid 排序输出房间，比较一律按 name 对齐。
fn by_name(rep: &VirtualRoomsReport) -> BTreeMap<String, &VirtualRoom> {
    rep.virtual_rooms
        .iter()
        .map(|r| (r.name.clone().unwrap_or_else(|| panic!("room {} 未绑定名称: {r:?}", r.id)), r))
        .collect()
}

fn rel_close(a: f64, b: f64, rel: f64) -> bool {
    (a - b).abs() <= rel * a.abs().max(b.abs())
}

/// base 房间 bbox 并集对角线（≈18868）；坐标容差 = 1e-5 × 该值（≈0.189，覆盖 r2 两位小数取整）。
fn rooms_diag(rep: &VirtualRoomsReport) -> f64 {
    let mut u = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for r in &rep.virtual_rooms {
        u[0] = u[0].min(r.bbox[0]);
        u[1] = u[1].min(r.bbox[1]);
        u[2] = u[2].max(r.bbox[2]);
        u[3] = u[3].max(r.bbox[3]);
    }
    (u[2] - u[0]).hypot(u[3] - u[1])
}

fn assert_base_layout(rep: &VirtualRoomsReport) {
    assert!(
        rep.unit_to_mm == 1.0 && !rep.unit_inferred,
        "base: $INSUNITS=4 应得 unit_to_mm=1 且非推断，实际 {} / inferred={}",
        rep.unit_to_mm,
        rep.unit_inferred
    );
    assert_eq!(rep.virtual_rooms.len(), 3, "base: rooms={:?}", rep.virtual_rooms);
    let rooms = by_name(rep);
    assert_eq!(
        rooms.keys().map(String::as_str).collect::<Vec<_>>(),
        ["BEDROOM", "OFFICE", "STORAGE"],
        "base: 房间名"
    );
    // 几何真值：4000×3000；10000² − 3400² − 600²（核心筒子面 + 柱岛屿扣除）；3000²。
    for (name, want) in [("BEDROOM", 12_000_000.0), ("OFFICE", 88_080_000.0), ("STORAGE", 9_000_000.0)] {
        let got = rooms[name].area_cad;
        assert!(rel_close(got, want, 1e-6), "base/{name}: area_cad {got} vs 几何真值 {want}");
    }
}

fn assert_same_rooms(base: &VirtualRoomsReport, other: &VirtualRoomsReport, label: &str) {
    assert_eq!(
        other.virtual_rooms.len(),
        base.virtual_rooms.len(),
        "{label}: 房间数 rooms={:?}",
        other.virtual_rooms
    );
    assert_eq!(other.wall_pairs_detected, base.wall_pairs_detected, "{label}: wall_pairs_detected");
    assert_eq!(
        other.virtual_bridges_inserted, base.virtual_bridges_inserted,
        "{label}: virtual_bridges_inserted"
    );
    let (b, o) = (by_name(base), by_name(other));
    assert_eq!(o.keys().collect::<Vec<_>>(), b.keys().collect::<Vec<_>>(), "{label}: 房间名集合");
    for (name, bv) in &b {
        let ov = o[name];
        assert!(
            rel_close(ov.area_cad, bv.area_cad, 1e-6),
            "{label}/{name}: area_cad {} vs {}",
            ov.area_cad,
            bv.area_cad
        );
        assert!(
            rel_close(ov.perimeter_cad, bv.perimeter_cad, 1e-6),
            "{label}/{name}: perimeter_cad {} vs {}",
            ov.perimeter_cad,
            bv.perimeter_cad
        );
        assert_eq!(ov.labels, bv.labels, "{label}/{name}: labels");
        assert_eq!(ov.subtracted_islands, bv.subtracted_islands, "{label}/{name}: subtracted_islands");
        assert_eq!(ov.virtual_bridges_used, bv.virtual_bridges_used, "{label}/{name}: virtual_bridges_used");
    }
    let widths = |r: &VirtualRoomsReport| r.door_openings.iter().map(|d| d.clear_width_mm).collect::<Vec<_>>();
    assert_eq!(widths(other), widths(base), "{label}: door_openings clear_width_mm");
}

/// 只检查 subtracted_islands == 0 的房间（BEDROOM、STORAGE）：centroid_v ≈ map(centroid_base)。
fn assert_hole_free_centroids(
    base: &VirtualRoomsReport,
    other: &VirtualRoomsReport,
    map: impl Fn([f64; 2]) -> [f64; 2],
    label: &str,
) {
    let tol = 1e-5 * rooms_diag(base);
    let o = by_name(other);
    let mut checked = 0;
    for (name, bv) in by_name(base) {
        if bv.subtracted_islands != 0 {
            continue;
        }
        let (want, got) = (map(bv.centroid), o[&name].centroid);
        let d = (got[0] - want[0]).hypot(got[1] - want[1]);
        assert!(d <= tol, "{label}/{name}: centroid {got:?} vs 期望 {want:?}（偏差 {d} > tol {tol}）");
        checked += 1;
    }
    assert_eq!(checked, 2, "{label}: 无岛屿房间检查数");
}

/// 回正后全部房间 centroid 与 bbox 回到 base 坐标系（帧恒等，不涉及含洞房间 centroid 的取值语义）。
fn assert_frame_restored(base: &VirtualRoomsReport, other: &VirtualRoomsReport, label: &str) {
    let tol = 1e-5 * rooms_diag(base);
    let o = by_name(other);
    for (name, bv) in by_name(base) {
        let ov = o[&name];
        let d = (ov.centroid[0] - bv.centroid[0]).hypot(ov.centroid[1] - bv.centroid[1]);
        assert!(d <= tol, "{label}/{name}: centroid {:?} vs base {:?}", ov.centroid, bv.centroid);
        for k in 0..4 {
            assert!(
                (ov.bbox[k] - bv.bbox[k]).abs() <= tol,
                "{label}/{name}: bbox {:?} vs base {:?}",
                ov.bbox,
                bv.bbox
            );
        }
    }
}

#[test]
fn translation_1e6_preserves_rooms() {
    assert_no_cadpeek_env();
    let dir = TempDir::new().expect("tempdir");
    let base = extract(&write_variant(&dir, "base", IDENT), true);
    assert_base_layout(&base);
    for (stem, t) in [("t_pos", [1e6, 1e6]), ("t_neg", [-1e6, -1e6])] {
        let v = extract(&write_variant(&dir, stem, Xf { tx: t[0], ty: t[1], ..IDENT }), true);
        assert_same_rooms(&base, &v, stem);
        assert_hole_free_centroids(&base, &v, |p| [p[0] + t[0], p[1] + t[1]], stem);
    }
}

#[test]
fn rotation_30_90_preserves_rooms() {
    assert_no_cadpeek_env();
    let dir = TempDir::new().expect("tempdir");
    let base = extract(&write_variant(&dir, "base", IDENT), true);
    assert_base_layout(&base);
    // 无 $UCSXDIR：detect_ucs_deg 返回 0，按斜置 / 转置几何直接处理。
    let cases = [
        ("r30", c30(), 0.5, 30.0, [0.0, 0.0]),
        ("r90", 0.0, 1.0, 90.0, [0.0, 0.0]),
        ("r30_t1e6", c30(), 0.5, 30.0, [1e6, 1e6]),
    ];
    for (stem, c, s, rot_deg, t) in cases {
        let xf = Xf { tx: t[0], ty: t[1], c, s, rot_deg, ucs: None };
        let v = extract(&write_variant(&dir, stem, xf), true);
        assert_same_rooms(&base, &v, stem);
        assert_hole_free_centroids(
            &base,
            &v,
            |p| {
                let q = rot(p, c, s);
                [q[0] + t[0], q[1] + t[1]]
            },
            stem,
        );
    }
}

#[test]
fn auto_rotate_derotates_ucsxdir_layouts() {
    assert_no_cadpeek_env();
    let dir = TempDir::new().expect("tempdir");
    let base = extract(&write_variant(&dir, "base", IDENT), true);
    assert_base_layout(&base);
    // $UCSXDIR 与 3 条 TEXT 同角：near_ucs=3 ≥ max(floor(0.45·3), 3) 且 > near_zero=0 → 回正。
    let r30u = Xf { c: c30(), s: 0.5, rot_deg: 30.0, ucs: Some((c30(), 0.5)), ..IDENT };
    let r90u = Xf { c: 0.0, s: 1.0, rot_deg: 90.0, ucs: Some((0.0, 1.0)), ..IDENT };
    for (stem, xf) in [("r30u", r30u), ("r90u", r90u)] {
        let p = write_variant(&dir, stem, xf);
        let v = extract(&p, true);
        assert_same_rooms(&base, &v, stem);
        assert_frame_restored(&base, &v, stem);
    }
    // 对照：同一 r30u.dxf 关闭 auto_rotate → 保持斜置坐标，证明回正由 auto_rotate 路径产生。
    let raw = extract(&dir.path().join("r30u.dxf"), false);
    assert_same_rooms(&base, &raw, "r30u_no_rotate");
    assert_hole_free_centroids(&base, &raw, |p| rot(p, c30(), 0.5), "r30u_no_rotate");
}

#[test]
fn report_json_bytes_identical_across_calls_and_loads() {
    assert_no_cadpeek_env();
    let (dir_a, dir_b) = (TempDir::new().expect("tempdir a"), TempDir::new().expect("tempdir b"));
    let r30 = Xf { c: c30(), s: 0.5, rot_deg: 30.0, ..IDENT };
    let r30u = Xf { ucs: Some((c30(), 0.5)), ..r30 };
    for (stem, xf) in [("base", IDENT), ("r30", r30), ("r30u", r30u)] {
        let (pa, pb) = (write_variant(&dir_a, stem, xf), write_variant(&dir_b, stem, xf));
        let first = extract(&pa, true);
        assert_eq!(first.virtual_rooms.len(), 3, "{stem}: rooms={:?}", first.virtual_rooms);
        let s1 = serde_json::to_string(&first).expect("serialize first");
        // 同一路径第二次调用：文档缓存命中，房间与 HashMap/HashSet 中间结构重新计算。
        let s2 = serde_json::to_string(&extract(&pa, true)).expect("serialize second");
        // 另一路径：load_cad_doc 不经缓存独立加载，并覆盖 extract_virtual_rooms_from_doc 入口。
        let pb_str = pb.to_str().expect("utf-8 temp path");
        let (doc, _probe) = load_cad_doc(&pb).unwrap_or_else(|e| panic!("load_cad_doc({pb_str}) failed: {e}"));
        let indep = extract_virtual_rooms_from_doc(&doc, pb_str, "Model", true, None)
            .unwrap_or_else(|e| panic!("extract_virtual_rooms_from_doc({pb_str}) failed: {e}"));
        let relocated = serde_json::to_string(&extract(&pb, true)).unwrap();
        assert_eq!(s1, s2, "{stem}: repeat file load");
        assert_eq!(s1, relocated, "{stem}: identical content at another location");

        // A caller can mutate an in-memory document without touching the file.
        // It must never acquire a snapshot ID or a query selector from its path.
        // Compare every other byte, including all instance paths and placements.
        let mut detached = first.clone();
        for room in &mut detached.virtual_rooms {
            let ev = room.area_evidence.as_mut().unwrap();
            assert!(ev.doc_id.take().is_some());
            assert!(ev.instances.iter().any(|r| r["source_ref"].is_string()));
            for instance in &mut ev.instances {
                instance["source_ref"] = serde_json::Value::Null;
            }
        }
        assert_eq!(
            serde_json::to_string(&detached).unwrap(),
            serde_json::to_string(&indep).unwrap(),
            "{stem}: detached document",
        );
    }
}
