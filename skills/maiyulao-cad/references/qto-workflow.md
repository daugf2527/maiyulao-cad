# 官方全专业 AI 算量标准 Workflow（1 份通用母版 + 4 张可插拔场景规则卡）

> 本文档跟随 `skills/maiyulao-cad` 随 Claude Code / Codex / Cursor / Gemini CLI 插件一同分发。深度装饰/土建计价细节另见 [`docs/ai-qto-playbook.md`](../../../docs/ai-qto-playbook.md)。
>
> **设计原则**：AI 拿到任意 CAD 图纸后，先用 **通用母版**（Step 1~6）把视口、比例、点/线/面纯几何与表账核准；再根据图纸图层/图签**自动识别所属专业，按需只挂载下方 1~2 张场景规则卡**，避免拿建筑踢脚线逻辑去套水电、或拿水电逻辑漏掉建筑叠画填充。

---

## 一、可直接复制使用的「全专业通用算量母版 Prompt」

### 中文通用版（粘贴给 DeepSeek / Claude / Codex / Cursor 等任意 AI）

```text
请使用 maiyulao-cad（优先通过 cad_eval）对图纸 `<图纸路径>` 进行可溯源工程算量，并先识别专业、再挂载对应算量规则。严格遵守以下 6 步接口顺序，严禁把未核对的数据脑补成确定数值：

1. 【定专业·锁视口·防超载】先调用 `const doc = cad.open(file)`、`doc.summary()` 与 `doc.viewports({ layout: "all" })`；根据 `layers`、`blocks` 和图签识别本图专业（建筑装修 / 机电安装 / 土建结构 / 市政园林 / 机械钢结构），仅激活对应规则卡（见下文卡片 A~D）。若有 20+ 布局，严禁直接跑 `cad.measure(file, { layout: "all" })`；必须以目标图纸所属 PaperSpace 视口的 `clip_model_bbox`（及排除 `frozen_layers_in_vp`）作为后续所有查询和算量的 `bbox` 边界，隔离备份图与远距飞点。
2. 【验尺子·抓假标·查完整度】调用 `cad.measure(file, { layout })` 与 `cad.audit(file, { layout })` 检查 `scale_source`、`total_net_area_m2`（若为 `null` 禁止乱乘默认换算系数）、`xref_status` 与 `degraded_hints`；再调 `doc.dimensions()` 排查所有 `is_overridden && Math.abs(mismatch_delta) > 1` 的手工篡改假标注。
3. 【点状构件·块计数与炸开巡检】调用 `doc.inserts({ bbox })` 与 `cad.measure(file, { only: "blocks", layout, bbox })` 统计设备/阀门/风口/门窗/紧固件等图块；核对是否存在图例模板自身被重复计入，或大量构件被炸开到 `0` 层未成块。
4. 【线状通道·几何关系拆解】对墙线、风管双线、管线桥架、道路边线或结构梁线，调用 `doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, against_max_gap, bbox })`：按原生长度筛出端头候选 `short_cap_len`（仅两端都接横向线的 `short_cap_bridged_len` 当真封口扣除，`short_cap_isolated_len` 孤立短线与 `short_cap_dangling_len` 需复核；被 `bbox` 切短的长线计入 `clip_short_len` 且仍在 `unique_len` 内，分区可直接相加）、合并同层共线重画 `collinear_dup_len`、识别平行双线中心线长 `paired_centerline_approx_len` 与单线 `unpaired_len`，并核对跨层贴合重合量 `against_matched_len`。
5. 【面状区域·按图纹分组并集与范围裁剪】对 `HATCH` 填充层（地面/吊顶/防水/铺装/绿化/截面），严禁直接 `sum(h.area)` 或盲目按整层合并；必须先按 `(layer, hatch.pattern.name, color)` 分组，再分别调用 `cad.booleanPolygons("union", groupHatches, [])` 拿去重净面积 `area` 与外环+洞口净周长 `perimeter`。若图内存在分区/科室范围闭合多段线，用 `cad.booleanPolygons("intersection", hatches, scopePoly)` 精确裁剪分区；再用 `doc.loops({ bbox })` 与房间/区域文字做未填充漏算交叉巡检。
6. 【补隐藏维度·对表账·视觉抽检收口】用 `doc.texts({ bbox })` 和 `cad.inspect(file)` 原生表格提取 2D 平面未表达的维度（层高、立管高差、板厚/壁厚、密度单重、材料做法表、门窗/BOM 明细），按项目指定计价/算量口径核算；最后用 `cad.render(file, "qto-check.jpg", { layout, max_px: 1200, max_kb: 100, grid: true })` 抽检视口与图层。输出按「①识别专业与已锁定口径 ②分项工程量表（附图层/图纹/样本句柄/计算式） ③待确认假设与异常清单（假标注/未填充区/缺失高度或炸开符号）」三段呈现。
```

### Universal English Template (`cad_eval` Cross-Discipline Master Prompt)

```text
Perform an auditable, cross-discipline quantity takeoff on `<drawing_path>` via `maiyulao-cad` (`cad_eval`). Auto-detect the discipline first, apply the matching discipline rule card, and follow this strict 6-step API sequence without fabricating unverified defaults:

1. Discipline, Layout & Viewport Pinning: Call `cad.open(file)`, `doc.summary()`, and `doc.viewports({ layout: "all" })`. Identify the discipline (`AEC/Interior`, `MEP`, `Structural/Civil/Landscape`, or `MCAD/Steel BOM`) from `layers`/`blocks`, avoid running `cad.measure(..., { layout: "all" })` on huge 20+ layout files, and use each target PaperSpace viewport's `clip_model_bbox` and `frozen_layers_in_vp` to isolate the working zone from far-origin outliers and backup copies.
2. Calibration, Health & Fake-Dim Audit: Run `cad.measure` / `cad.audit` on the target layout (`scale_source`, `total_net_area_m2 === null` means uncalibrated — do NOT invent mm/scale multipliers) and inspect `doc.dimensions()` for `is_overridden && Math.abs(mismatch_delta) > 1`.
3. Point Objects & Block Reconciliation: Query `doc.inserts({ bbox })` and `cad.measure(..., { only: "blocks" })`; exclude legend template frames and warn if symbols appear exploded onto layer `"0"`.
4. Linear Runs & Double-Line Bands: Run `doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, against_max_gap, bbox })` to separate end-cap candidates by native pre-clip length (`short_cap_len`; deduct only `short_cap_bridged_len`, review `short_cap_dangling_len`/`short_cap_isolated_len`; bbox-cut stubs stay in `unique_len` as `clip_short_len`, so zone totals add up), collinear duplicates (`collinear_dup_len`), double-line paired centerlines (`paired_centerline_approx_len`), unpaired runs (`unpaired_len`), and cross-layer overlaps (`against_matched_len`).
5. Surface Fills & Zone Clipping: Query `doc.entities({ type: "HATCH", layer, bbox })`, group by `(layer, hatch.pattern.name, color)` (never mix distinct materials sharing one layer name or sum raw `h.area`), merge each group with `cad.booleanPolygons("union", groupHatches, [])` for net `area` and `perimeter`, intersect against closed zone boundary polylines when splitting sub-areas, and cross-check unhatched loops via `doc.loops({ bbox })`.
6. Hidden Dimensions, Schedule Binding & Visual Check: Extract heights, riser/vertical drops, thicknesses, unit weights, and opening/BOM schedules from `doc.texts({ bbox })` and `cad.inspect()` tables, inspect `cad.render(..., { max_px: 1200, max_kb: 100, grid: true })`, and report outputs in three sections: (a) Locked Scope & Unverified Assumptions, (b) Itemized Quantities with `{ layer, pattern, sample_handles, formula }`, and (c) Anomalies (fake dims, missing hatches, missing schedule metadata).
```

---

## 二、4 张可插拔场景规则卡（AI 根据图纸特征自动择卡挂载）

### 卡片 A · 建筑装饰 / 室内天地墙（识别特征：`天棚/吊顶/地面/填充/墙/门窗/踢脚/饰面`）
1. **混层图纹必拆**：同一「地面/天棚填充」图层内常靠 `hatch.pattern.name` + `color` 区分不同材料（如 PVC 拼花带 vs 橡胶卷材 vs 防滑地砖）；必须先分组算并集，再对照渲染图和图例把跨层同材质（如走廊拼花+主区铺装）合并。
2. **用范围线多边形精确分科室/分区**：发现「范围线/分区框」闭合多段线时，务必用 `cad.booleanPolygons("intersection", hatches, scopePoly)` 算各区面积。
3. **分清 `"含踢脚"` 口径**：清单注明「某材料（含踢脚，上卷 100mm）」且未单列踢脚线项时，上卷踢脚通常包含在综合单价中、面积按净地坪投影计（**勿擅自再加 `周长 × 0.12m`**）；仅单列踢脚项时用 `perimeter`。
4. **双面墙 vs 单面贴砖 & 成品隔断**：用 `doc.segmentRelations()` 区分砌体/双面粉刷（`2 × 中心线 - 门窗洞`）与单侧内皮贴砖（仅计单侧）；**成品卫生间隔断、矮墙**严禁按全层高 `3.0m+` 计算，必须单列大样高度或标待确认。
5. **计价规范三选一明示**：执行 `GB/T 50854-2024`（小孔 `≤0.3m²` 常见规则、块料按图示尺寸与侧壁口径）、`RICS NRM2`（`>0.5m²` 扣减分界）或 `DIN 18350 VOB/C`（`≤2.5m²` 门限），必须与用户锁定口径。

### 卡片 B · 机电安装 MEP（识别特征：`风管/DUCT/送风/排风/水管/给水/排水/消火栓/桥架/照明/配电`）
1. **点状计数防炸开 & 扣图例**：先看 `doc.inserts()` 是否命中目标风口/阀门/灯具/开关/消火栓；若 `0` 层实体极多且关键图块为 `0`，**明确预警存在炸开图元盲区**，不可把 `0` 个块直接报成「工程量 = 0」；统计全图时扣减图例表自带的模板块实例。
2. **线状管网按系统图层 + 规格分组**：用 `doc.segmentRelations({ layer, parallel_gap, collinear_tol, bbox })` 对给排水管/电气线管/桥架去除同层重画；对**双线矩形通风管道**配 `parallel_gap` 提取 `paired_centerline_approx_len` 作中心线长度，结合附近 `doc.texts()` 里的尺寸标注（如 `800×320`）换算风管展开铁皮面积，并用 `against_layer` 核对保温/套管重叠。
3. **强制补齐 2D 缺失的第三维（防系统性漏算 20%~40%）**：2D 平面图看不到**立管垂直高差、过梁上翻/下弯、配电箱半周长预留、卫生洁具支管短竖管**——必须从 `doc.texts()` 的楼层标高/设计说明/系统图提取立管高度并单列计算式，无系统图支撑时在「待确认清单」按管井/立管标记。

### 卡片 C · 土建结构 / 市政园林与总图（识别特征：`AXIS/Column/Beam/Slab/排水沟/绿化/铺装/路沿石/检查井`）
1. **大坐标与斜交地形防丢精度**：`maiyulao-cad` 底层布尔引擎与线段分析均带局部原点平移，可直接输入坐标较大的测绘/总图；但必须先通过 `doc.summary()` 与 `doc.viewports()` 排查图幅外坐标图框飞点。
2. **面域与线性收边**：广场铺装、绿化种植土、屋面防水用 `cad.booleanPolygons("union", ...)` 算严格去重净面积；**路沿石 / 花池压顶 / 散水外边线 / 路面标线长度**可直接读取同组并集结果的 `perimeter`（无内部分块接缝冗余）。
3. **土建构件扣减核对**：核查 `Column` 柱占位、`Shaft` 井道洞口是否已从现浇板/垫层填充中镂空（查 `hatch.boundary_loops` 中 `hole` 数量）；结合结构总说明里的板厚/梁高与配筋表（`KL/KZ`），缺失截面或标高时显式标为待确认。

### 卡片 D · 机械零件 / 钢结构详图 BOM（识别特征：`PART/BOLT/WELD/H1..Hn/剖面/明细栏/PMI/件号`）
1. **单件与截面净面积/理论重**：优先提取闭合轮廓与内孔（`HATCH` `outer - holes` 或 `doc.loops()`/`cad.measure`），得到净截面积、外周长（切割路径长度基准）及孔径分布（`doc.entities({ type: "CIRCLE" })` 分半径聚合）。
2. **图块 BOM 与明细表自动对账**：先调 `cad.measure(file, { only: "blocks" })` 和 `doc.inserts()` 核对标准件/螺栓/焊点符号实例数，并与 `cad.inspect()` 抽取出的图内标题栏/明细表（`tables`）逐项交叉比对件数与规格；存在多视图（主/俯/左/剖面）同时画同一零件时，**必须按视图区域 `bbox` 隔离后再数孔或测边长**，严防三视图重复统计 3 倍。
3. **精度与加工要求体检**：用 `cad.audit(file, { domain: "mcad" })` 和 `doc.dimensions()` 检查是否存在被人为篡改的假公差标注；表面粗糙度、焊缝脚高、材料密度/板厚未从明细表识别到时明示列出。

---

## 三、通用 6 步接口调用防踩坑速查

| 步骤 | 首选 `cad_eval` 调用 | 高频踩坑（严禁） | 正确做法 |
|---|---|---|---|
| **1** | `doc.summary()` + `doc.viewports({ layout: "all" })` | 看到有 PaperSpace 就直接 `cad.measure(f, { layout: "all" })`，或忽视备份图框/多视图重复投影 | 多布局秒取视口 `clip_model_bbox` 与 `frozen_layers_in_vp`；单零件多视图或分科室用 `bbox` 隔离 |
| **2** | `cad.audit()` + `doc.dimensions()` | `total_net_area_m2: null` 时脑补毫米换算；盲信文字改写的假标注 | 查 `scale_source` 和 `is_overridden && Math.abs(mismatch_delta) > 1` |
| **3** | `doc.inserts({ bbox })` + `cad.measure({ only: "blocks" })` | 漏扣图例表里的示例块；`0` 层炸开图元直接当成数量 0 | 对账 `inspect` 图例表；炸开风险显式告警 |
| **4** | `doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, bbox })` | 整层线长粗暴 `÷ 2`；双线风管/双线墙/单面线混算 | 按 `paired_centerline_approx_len`、`unpaired_len`、`short_cap_bridged_len`（真封口）/`short_cap_isolated_len`（孤立短线）、`clip_short_len`、`against_matched_len` 分列 |
| **5** | `doc.entities({ type: "HATCH", bbox })` 按 `(layer, pattern, color)` 分组 → `booleanPolygons("union")` | 只按层名汇总 `sum(h.area)`，或同一层混装多种材料图纹直接加和 | 按图纹+颜色拆组去重；有范围线多边形时再用 `intersection` 裁剪；再用 `doc.loops()` 查漏填 |
| **6** | `doc.texts({ bbox })` + `cad.inspect()` 表格 + `cad.render(..., { max_px: 1200, max_kb: 100, grid: true })` | 不看图、不补立管/层高/板厚等 2D 缺失第三维直接吐总价 | 补齐表账与三维系数；无表支撑参数一律入「待确认清单」并附图验证 |
