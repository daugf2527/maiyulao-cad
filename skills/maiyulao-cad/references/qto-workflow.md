# 官方 AI 算量标准化 Workflow & 复制即用 Prompt 模板

> 本文档跟随 `skills/maiyulao-cad` 随 Claude Code / Codex / Cursor / Gemini CLI 插件一同分发。完整技术细则与标准对照表另见仓库 [`docs/ai-qto-playbook.md`](../../../docs/ai-qto-playbook.md)。

---

## 一、直接复制使用的官方算量 Prompt（发给任意 AI 助手）

### 中文通用版（适合装饰 / 建筑 / 天地墙 / 暖通水电工程算量）

```text
请使用 maiyulao-cad（优先通过 cad_eval）对图纸 `<图纸路径>` 进行可溯源工程算量。务必严格按以下 7 步接口顺序执行，严禁直接累加 HATCH 面积或把线段总长直接除以 2：

1. 【定范围·防超载】先调 `const doc = cad.open(file)`、`doc.summary()` 与 `doc.viewports({ layout: "all" })`；确认图纸单位、所有布局及 PaperSpace 视口的 `clip_model_bbox` 与 `frozen_layers_in_vp`。若有 20+ 个布局，禁止直接跑 `cad.measure(file, { layout: "all" })`；若模型空间存在远距飞点图块，必须用目标视口 `clip_model_bbox` 作为后续 `bbox` 隔离过滤。
2. 【验尺子·抓假标】调用 `cad.measure(file, { layout })` 与 `cad.audit(file, { layout })` 查看 `scale_source`、`total_net_area_m2`（若为 `null` 则必须停止猜测直接报错或改用可信标注反算）、`xref_status` 与 `degraded_hints`；再调 `doc.dimensions()` 列出所有 `is_overridden && Math.abs(mismatch_delta) > 1` 的篡改假标注。
3. 【算天地·按图纹分组并集+范围裁剪】对地面/天棚等 `HATCH` 图层，先按 `(layer, hatch.pattern.name, color)` 分组（严禁同一图层多种图纹/材质直接混算），再对每组调用 `cad.booleanPolygons("union", groupHatches, [])` 得到去重净面积 `area` 与净周长 `perimeter`；若有科室/分区范围线图层，再用 `cad.booleanPolygons("intersection", hatches, scopePoly)` 精确空间裁剪。同时用 `doc.loops({ bbox })` 或房间名称检查"有房名却 0 填充"的漏算房间。
4. 【拆线网·墙面/踢脚/饰面】对墙体与饰面线条图层，调用 `doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, against_max_gap, bbox })`，显式区分：短端封口线 `short_cap_len`、同层共线重叠 `collinear_dup_len`、双线平行成对墙中心线 `paired_centerline_approx_len`、单侧未配对长线 `unpaired_len` 与跨层紧贴重合量 `against_matched_len`。结合语义判断双面抹灰/单面贴砖，并将成品卫生间隔断、矮墙从全层高扣除。
5. 【读做法·绑高差洞口】用 `doc.texts({ bbox })` 与 `cad.inspect(file)` 的表格提取层高、吊顶标高（含灯槽/窗帘盒展开）、墙裙高度及门窗表（如 `M/FM/C` 编号对应宽高与数量）。
6. 【套口径·核对踢脚口径、不静默编造】明确依据当前项目适用的计价规则（例如 `GB/T 50854-2024` / `RICS NRM2` / `DIN 18350 VOB/C`）计算门窗洞扣减与侧壁处理；注意区分 `"（含踢脚）"`（多为单价含上卷踢脚、面积按水平投影计）与 `"单列踢脚线"`（使用 `perimeter` 另算）；任何未指定口径、缺少大样/净高、或未标定比例的数据，一律置入「待确认假设清单」，禁止自行脑补默认值。
7. 【出截图·交闭环账】用 `cad.render(file, "qto-check.jpg", { layout, max_px: 1200, max_kb: 100, grid: true })` 抽检视口范围与图层，最后按「①已锁定口径与待确认清单 ②天地墙分项工程量表（含图层/句柄/计算式） ③漏填及假标注异常清单」三段格式输出。
```

### English / International Template (`cad_eval` Workflow Prompt)

```text
Perform an auditable quantity takeoff on `<drawing_path>` using `maiyulao-cad` (`cad_eval`). Follow this strict 7-step API call order and never sum raw `HATCH` areas or blindly divide raw line length by 2:

1. Scope & Viewport Pinning: Call `cad.open(file)`, `doc.summary()`, and `doc.viewports({ layout: "all" })` first. Pin `clip_model_bbox` and `frozen_layers_in_vp` to isolate the target sheet zone from far-origin outliers, and avoid running `cad.measure(..., { layout: "all" })` on huge multi-layout files.
2. Calibration & Anomaly Audit: Run `cad.measure` / `cad.audit` on the target layout (`scale_source`, `total_net_area_m2 === null` means uncalibrated — do NOT invent mm multipliers) and check `doc.dimensions()` for `is_overridden && Math.abs(mismatch_delta) > 1`.
3. Slab / Ceiling Fill Deduplication: Query `doc.entities({ type: "HATCH", layer, bbox })`, group by `(layer, hatch.pattern.name, color)` before calling `cad.booleanPolygons("union", groupHatches, [])` (never mix distinct materials sharing one layer name!), intersect with zone boundary polylines via `cad.booleanPolygons("intersection", ...)` when splitting departments, report net `area`, `perimeter`, and overlap ratio, and cross-check unhatched rooms using `doc.loops({ bbox })` and room text labels.
4. Wall / Finish Line Decomposition: Run `doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, against_max_gap, bbox })` to separate end-caps (`short_cap_len`), collinear duplicates (`collinear_dup_len`), double-line pairs (`paired_centerline_approx_len`), single-face runs (`unpaired_len`), and cross-layer overlaps (`against_matched_len`). Distinguish full-height walls vs single-face finishes vs partial-height partitions.
5. Schedule & Height Binding: Read elevation/finish notes and door/window schedules from `doc.texts({ bbox })` and `cad.inspect()` tables.
6. Explicit Standard Rules: Apply the requested measurement standard (`GB/T 50854-2024`, `RICS NRM2`, or `DIN 18350`) for openings/reveals, listing all missing heights or unconfirmed rules explicitly under "Assumptions & Unverified Items".
7. Visual Spot-Check & Output: Inspect `cad.render(file, "qto-check.jpg", { max_px: 1200, max_kb: 100, grid: true })` and deliver quantities with `{ layer, sample_handles, formula, evidence_status }`.
```

---

## 二、7 步接口调用决策流（防踩坑对照表）

| 步骤 | 推荐接口调用 | 常见 AI 踩坑行为（禁止） | 正确判据与容错动作 |
|---|---|---|---|
| **Step 1** | `doc.summary()` + `doc.viewports({ layout: "all" })` | 看到有 PaperSpace 就直接 `cad.measure(f, { layout: "all" })`，或直接信 `Model` 超大 `bbox` | 多布局先用 `doc.viewports({ layout: "all" })` 毫秒取视口边界 `clip_model_bbox`，再逐区裁剪扫描 |
| **Step 2** | `cad.audit()` + `doc.dimensions()` | 无视 `total_net_area_m2: null`，自己按 `1:100` 或 `mm` 乱乘 | 先核 `scale_source` 和 `is_overridden`；假标注超限立即警告并暂停采信尺寸文字 |
| **Step 3** | `doc.entities({ type: "HATCH", bbox })` 按 `(layer, pattern, color)` 分组 → `cad.booleanPolygons("union")` + 范围框 `intersection` | 只按层名汇总 `sum(h.area)`，把同层不同图纹的多种材质混算，或没用范围线多边形精确分科室 | 并集给出精确净 `area` 与外框/内洞 `perimeter`；跨层同材质（结合渲染图和图例）后再合并，并用闭合范围线交集裁剪 |
| **Step 4** | `doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, bbox })` | 全图线长 `rawLen / 2`，误把 200mm 封口线/重画线/单侧瓷砖当双面墙 | 按 `paired_centerline_approx_len`、`unpaired_len`、`short_cap_len`、`against_matched_len` 分列核算 |
| **Step 5** | `doc.loops({ bbox })` + `doc.texts({ bbox })` | 只算已有 `HATCH`，漏掉没画填充的卫生间/井道/走廊 | 用 `doc.pointInLoop()` 或 bbox 相交反查房间文字是否落在已有 HATCH 内，列出漏填清单 |
| **Step 6** | `cad.inspect()` 原生表格 + `doc.texts()` 关键字检索 | 硬套 `3.0m` 层高或把 `1.9m` 厕所隔断当砌体墙 | 按做法表/门窗表分房间绑定高度与洞口尺寸；缺做法表标 `待核实` |
| **Step 7** | `cad.render(..., { max_px: 1200, max_kb: 100, grid: true })` | 不看图只吐 JSON，视口冻结层/天正未转 T3 实体全部算漏却不自知 | 一图一查 `frozen_layers_in_vp` + 网格截图标尺确认几何与文字完整可见 |
