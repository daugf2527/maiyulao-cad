# AI × Maiyulao CAD 工程算量标准清单（全专业通用底座 + 装饰/MEP/市政/机械扩展）

> **给使用本工具的 AI Agent 与造价/设计工程师**：如果只需要复制即用的 **「1 份全专业通用母版 Prompt + 4 张可插拔场景规则卡」**，请直接看随 Skill 分发的 [`skills/maiyulao-cad/references/qto-workflow.md`](../skills/maiyulao-cad/references/qto-workflow.md)。本文档重点展开建筑装饰天地墙的计价规范与实图核对细节，并在文末附带跨专业规则卡索引。
>
> 核心原则：**Rust 内核只提供"绝对保真的纯几何算子与视口/图层元数据"，绝不把行业定额或硬编码毫米阈值塞进内核；AI 负责识别业务语义、选视口、绑做法、套口径、并把无法从图纸闭环的缺口显式标为"待确认"。**

---

## 一、工具能力与 AI 分工边界

| 任务类型 | 交给 `maiyulao-cad`（Rust 确定性计算） | 交给 AI Agent（语义分类与口径推理） |
|---|---|---|
| **视口与区域隔离** | `doc.viewports({ layout: "all" })` 毫秒级提取 PaperSpace `clip_model_bbox`、比例 `scale_ratio` 和 `frozen_layers_in_vp` | 判断哪个布局/视口对应哪张施工图（如平面布置 vs 天花图 vs 地面图），排除详图框和飞点坐标 |
| **比例与标注校验** | `cad.measure()` 双层面积闸门、`cad.audit()`、`doc.dimensions()` 返回 `is_overridden` 与 `mismatch_delta` | 发现未标定（`total_net_area_m2 == null`）或手改假标注时，改用可靠尺寸链重标或暂停报价 |
| **天 / 地填充去重与周长** | `doc.entities({ type: "HATCH" })`（含完整 `boundary_loops` 外环/洞口/孤岛）+ `cad.booleanPolygons("union", hatches, [])` 返回去重净 `area` 和 `perimeter` | 判断哪层是地面主铺装、哪层是波打线/门槛石/吊顶跌级/反光灯槽，剔除"叠画重复算 2.6 倍"的填充 |
| **墙 / 踢脚 / 饰面线网** | `doc.segmentRelations({ layer, against_layer, parallel_gap, max_cap_len, bbox })` 自动拆分端头短封闭线、共线重叠、平行双线对与跨层重合 | 判断平行双线是否应 `÷ 2` 取中心线（砌体隔墙）还是单侧计面（单房内贴瓷砖），排除卫生间成品隔断（非全高） |
| **高差、做法与洞口扣减** | `doc.texts()`、`cad.inspect()` 原生表格、`doc.inserts()` 门窗块统计、`cad.render()` 局部高清截图 | 读取"设计说明 / 装修做法表 / 门窗表"，提取净高/墙裙高/窗帘盒展开、套用指定工程量计算规范（国标/英标/德标） |

---

## 二、AI 算量预检与执行清单（逐项打勾，严禁跳步）

### Checklist 1：定布局、定视口、踢离群坐标（最常见 10 倍错算源头）

- [ ] **禁止直接对 20+ 张布局的大型医院/综合体图纸运行 `cad.measure(file, { layout: "all" })`**：全布局闭环缝合耗时极长。先调极速元数据：
  1. `const doc = cad.open(file);`
  2. `doc.summary({ include_frames: true })` —— 读取 `units`、`insunits_code`、`layouts[]`、`layers[]`、`bbox`。
  3. `doc.viewports({ layout: "all" })` —— 毫秒级拿到所有 PaperSpace 布局的视口多边形、模型空间裁剪框 `clip_model_bbox`、视口比例 `scale_ratio` 和视口冻结层 `frozen_layers_in_vp`。
- [ ] **处理模型空间大视野与飞点**：施工图常在 `Model` 外围放大量大样图/废弃底图，导致整图 `bbox` 远大于单层平面（如百米之外有个孤立图块）。必须以目标图纸所属 PaperSpace **视口 `clip_model_bbox`（或目标图框 bbox）** 作为后续查询/线段裁剪边界。
- [ ] **确认图层可见性与 XREF / 天正状态**：检查 `cad.audit(file)` 或 `cad.inspect(file)` 的 `xref_status`、`hidden_by_layer`、`degraded_hints`。若为天正建筑/给排水/暖通源图，先确认墙体/门窗是否为已转 `T3` 的可见实体还是未炸开自定义对象（核对实际提取的实体数是否过少）。

### Checklist 2：尺子与真假标注体检（零比例幻觉）

- [ ] 核对 `scale_source`、`unit_mismatch_warning` 与 `total_net_area_m2`：若为 `null`，检查 `area_m2_unavailable_reason`，**绝不自补默认毫米换算**。
- [ ] 检查假标注 tamper：`doc.dimensions().filter(d => d.is_overridden && Math.abs(d.mismatch_delta) > 1)`，若有大量被设计师手改文字的尺寸，说明标注不可直接作为面积/长度真值依据。
- [ ] 计算单位换算系数：常见 `$INSUNITS=4`（mm）下，长度乘 `1e-3` 得米 `m`，面积乘 `1e-6` 得平方米 `m²`。

### Checklist 3：地面 & 天棚（`地 / 天`）—— 按 `(图层, 图纹, 颜色)` 分组布尔去重 + 分区裁剪 + 漏填交叉检查

工程图最容易在这三处算错 `10%~100%`：
1. **同一图层名下混装多种填充图案（`hatch.pattern.name`）和颜色（`color`）代表完全不同的材质！**（例如同一地面填充层内同时用 `STEEL`、`卵石砌体`、`ZIGZAG`、`_USER` 分别表示 PVC 拼花带、橡胶卷材嵌边、橡胶主面与防滑地砖；若只按图层汇总并集，会把不同材料张冠李戴或漏算一整个材料大项！）
2. **叠画重复填充**：同一吊顶/地坪区域常叠画多层造型框或网格，直接累加 `sum(ent.area)` 常见偏大 **`1.5× ~ 2.7×`**。
3. **跨分区混淆**：多科室/多楼层共享同一张 Model 图纸时，常存在独立「范围线」多边形或右侧备份图；未用范围多边形交集裁剪会混入其它区域面积。

- [ ] **1. 必须先按 `(layer, pattern, color)` 分组，再分别做二维布尔并集去重**：
  ```js
  const hatches = doc.entities({ type: "HATCH", layer: TARGET_LAYERS, bbox: WORK_BBOX });
  // 先按 (layer, pattern.name, color) 拆组，再各自 booleanPolygons('union')，切忌盲目按整层合并！
  const unionRes = cad.booleanPolygons("union", groupHatches, []);
  // unionRes.area      = 严格扣除重叠与洞口后的净面积
  // unionRes.perimeter = 严格合并所有外轮廓+内洞周长（零内部分割拼缝线，可直接作踢脚/收边/阴角线参考基数）
  ```
- [ ] **2. 跨图层同类图纹合并 + 用分区范围多边形裁剪（有范围线图层时必做）**：
  - 结合渲染图和图例判断材质归属（例如某图元虽分布在填充1和填充2两个图层，但图纹分别是走廊波打 `STEEL` 与主区 `塑料` -> 合并入同材质并集；`ZIGZAG` + `卵石砌体` 均在洁净手术室内 -> 合并入橡胶卷材并集）。
  - 若图内存在科室/分区闭合多段线（如范围线图层），用 `cad.booleanPolygons("intersection", hatches, scopePolygon)` 精确统计各分区净量，**严禁按主观 X/Y 直线粗切或漏剔除画幅外偏移备份图**。
- [ ] **3. 分清 `"综合单价含踢脚"` 与 `"独立列项踢脚"`**：
  - 单独核对 **过门石 / 门槛石**（判断是否计入石材还是并入门洞）；
  - 查看清单说明：若写明 `"某卷材（含踢脚，上卷100mm）"`，先比对平面净填充面积——许多劳务/工程清单是**把上卷踢脚费用计入综合单价，工程量本身仍按水平地面投影计算**；**切忌未核实口径就擅自额外加算 `周长 × 0.12m` 踢脚面积**。仅当清单明确单列踢脚线项时，才使用 `unionRes.perimeter`。
- [ ] **3. 天棚附加项必须核对**：
  - 分离不同 **吊顶标高分区**（如 +2.4m / +2.6m / +2.8m，不要把降板风井或留空当吊顶）。
  - 检查 **跌级侧立面、窗帘盒、暗藏灯槽展开面积**（用去重内洞/造型环周长 `perimeter` × 做法表或大样立面高度，无大样高度时标 `待核对`）。
- [ ] **4. 漏填反向巡检（防漏项）**：
  - 提取该区域房间文本标签或 `doc.loops({ bbox: WORK_BBOX })` 封闭房间轮廓，找出**有房间名称却没有被地坪/天棚 `HATCH` 覆盖的闭合空间**（实操中常有卫生间/污洗间/强弱电井设计师忘加 HATCH），将缺失房号单独列入「待补算异常清单」。

### Checklist 4：墙体与墙面饰面（`墙`）—— `segmentRelations` 精确拆解线网

工程图里的墙线图元极易混杂 **端头短封口线、设计师重叠复画线、双线砌体、单侧瓷砖线、成品隔断线**。严禁简单把线段总长直接 `÷ 2` 或直接乘层高！

- [ ] **1. 用 `doc.segmentRelations()` 一次性做完纯几何拆解**：
  ```js
  const wallRel = doc.segmentRelations({
    layer: WALL_LAYERS,          // 目标墙/饰面图层
    against_layer: BASE_WALLS,   // 可选：叠加比对的土建/基准墙图层
    parallel_gap: [40, 350],     // 按当前图纸单位填入目标双线墙厚度区间，如 mm 单位 [40, 350]
    max_cap_len: 350,            // 原生长度 <= 350mm 的线列为端头候选（按裁剪前长度判定，bbox 切短的长墙线不受影响）
    against_max_gap: 350,        // 跨层贴合判距（饰面是否紧贴土建墙面）
    bbox: WORK_BBOX
  });
  ```
- [ ] **2. 读懂返回指标并与实际构件对齐**：
  - `short_cap_len`：**按长度筛出的端头候选**（判定用线段裁剪前的原生长度，`bbox` 把长墙线切短不会让它变成候选），并非都是真封口：
    - `short_cap_bridged_len`：两端都接到同层横向线的短线，即门窗洞侧/墙端**真封口**，通常**不应算作墙中心线长**，只扣这一项；
    - `short_cap_dangling_len`（一端相接的 tick/短垛）与 `short_cap_isolated_len`（孤立短线，如独立短墙、设备短边）**不要直接当端头剔除**，需结合图层与大样人工复核；
  - `clipped_len` / `clipped_src_len`：被 `bbox` 裁剪的线在窗口内/裁剪前的长度；`clip_short_len` 是被分区边界切成 `<= max_cap_len` 的长线残段，**已计入** `unique_len`，分区汇总时各区 `unique_len` 直接相加即等于整图，不要再扣；
  - `collinear_dup_len`：同层完全或部分重画的共线冗余线长（已自动去重，不参与后续计长）。去重只在两段实际重叠区间内按 `collinear_tol` 对称判定，结果与绘制顺序、端点方向无关；不会把容差内的间隙补成实长，也不会沿近平行线链式传递合并，因此恒有 `unique_len <= main_len`；
  - `paired_centerline_approx_len`（`= 0.5 * paired_face_len`）：双线平行的墙体近似单道轴线长度；
    - 对**砌体/双面粉刷/双面乳胶漆隔墙**：`总墙面毛长 ≈ 2 × paired_centerline_approx_len + 单面处理逻辑`；
    - 对**仅一侧室内贴砖/护墙**：核对 `unpaired_len` 与 `against_matched_len` —— 贴砖若画在房间内皮单圈（未双面画），`unpaired_len` 直接是单面贴砖基线长，**切勿乘 2**！若某饰面线和土建墙重合但贴于室内单侧，也只计单面；
  - `against_matched_len`：提示目标图层与基准墙层的贴合重合量，防止「轻钢龙骨隔墙算一遍面层，土建墙外圈再算一遍同位置面层」。
- [ ] **3. 高危构件剔除与高度绑定**：
  - **卫生间成品隔断 / 矮墙 / 窗台挡水墙**：绝对不能按全层结构高度（如 `3.0m` / `3.6m`）或吊顶高算立面面积！必须按大样或产品标准高度（如厕所隔断 `1.8m~2.0m`、档水台 `0.15m~1.2m`）独立成项或从全高墙扣除；
  - **柱、管井与过梁包饰**：检查柱外包饰面是否已单独算周长，与墙面交接处不重不漏。

### Checklist 5：文本 / 表格绑定高差与门窗洞口尺寸

- [ ] 用 `doc.texts({ bbox })` 或 `cad.inspect()` 的表格列表搜索关键词：`设计说明`、`材料表`、`装修做法`、`门窗表`、`层高`、`标高`、`吊顶`、`墙裙`。
- [ ] 按门窗编号（如 `M1021 -> 1.0m × 2.1m`、`FM甲1221`、`C1518`）统计每区出现次数与单樘面积，并核对：
  - 该门洞位于**全高隔墙（双面扣）**，还是**单面贴砖内皮（扣 1 面）**，还是**邻空间交界无实体门**？
- [ ] 核对墙裙 vs 墙裙以上面层分段高度：`[0 .. 踢脚高]` → 踢脚线，`[踢脚 .. 墙裙高]` → 护墙板/瓷砖，`[墙裙 .. 吊顶/板底 (+ 返上 100~300mm)]` → 乳胶漆/涂料。

### Checklist 6：按项目合同口径明确选择扣减标准（不混用标准）

| 口径体系 | 常见门窗/孔洞扣减原则 | 块料/面层与门窗侧壁 | 适用核对重点 |
|---|---|---|---|
| **国标 `GB/T 50854-2024`**<br>（房屋建筑与装饰工程量计算标准） | 抹灰/涂料：扣除门窗洞口、空圈面积；孔洞面积 `≤ 0.3 m²` 通常不扣（按现行条文与项目清单特征核验）；墙内踢脚/墙垛按规则计 | 块料墙面按设计图示尺寸以**面积**计算；**门窗洞口及空圈侧壁**、窗台虎头砖等按规则计入或另列；踢脚线可按 `m` 或 `m²` | 注意吊顶内/墙裙后隐藏部分是否需满做防潮/底涂，以及踢脚线是否扣门洞 |
| **国际 `RICS NRM2`** | 常见小洞扣减分界为 `0.50 m²`（墙体/面层 ≤ `0.50 m²` 多不扣，`> 0.50 m²` 扣减），开口揭示侧边另计 Reveal | 明确区分 net measured area 与 laboured edges / reveals | 需统一工程量清单分部命名与单位制（公制 `m/m²` 或英制） |
| **德标 `DIN 18350 VOB/C`** | 传统抹灰/饰面常以单个洞口 `≤ 2.5 m²` 不扣除、洞口侧壁不再另计为常见工程规则（具体依当期版次与合同） | 大阈值忽略小洞以抵消侧壁收边人工 | 仅当合同明确按 DIN / VOB 执行时采用，禁止擅自套用到国内工程 |

> ⚠️ 若用户未指定计价规范或图内缺少做法表、层高、洞口净高，AI 必须在输出顶部用表格列出 **「本次计算已锁定口径 vs 待确认假设清单」**。

### Checklist 7：截图目视抽检 + 守恒闭环复核

- [ ] **视觉复核**：对主算量区域执行轻量渲染回看：
  `cad.render(file, "qto-check.jpg", { layout: TARGET_LAYOUT, max_px: 1200, max_kb: 100, grid: true })`，核对是否存在视口裁剪漏角、文字被冻结层掩盖或双线墙错判。
- [ ] **面积总账自洽检**：验证 `单层楼板毛范围 ≈ 地坪主材 + 卫生间/设备间 + 墙体柱井占位 + 未铺装区`，并输出可核验的清单表（分项、单位、图层、实体数/句柄样例、计算式、依据状态）。

---

## 三、可直接复制执行的 `cad_eval` 模板脚本

```js
// 示例：对指定图档中某个 PaperSpace 布局/视口执行「预检 + 天地填充去重 + 墙体线段拆解」
const FILE = "your-plan.dwg";
const LAYOUT = "Model"; // 或具体布局名如 "ZS-P-26"
const WALL_LAYERS = ["WALL", "A-WALL"];       // 按 summary.layers 实际层名填入
const FINISH_LAYERS = ["FINISH_TILE"];        // 可选：墙面饰面层
const HATCH_LAYERS = ["CEILING", "FLOOR"];    // 按 summary.layers 实际层名填入

const doc = cad.open(FILE, { layout: "Model", auto_rotate: false });
const summary = doc.summary({ include_frames: false });

// 1. 毫秒级获取全图 PaperSpace 视口（若存在布局图框，用目标视口 bbox 隔离其它区域与飞点）
const vps = doc.viewports({ layout: "all" });
const targetVp = LAYOUT === "Model" ? vps[0] : vps.find((v) => v.layout === LAYOUT) || vps[0];
const bbox = targetVp?.clip_model_bbox || summary.bbox;

// 2. 真假标注快速巡检
const fakeDims = doc.dimensions()
  .filter((d) => d.is_overridden && Math.abs(d.mismatch_delta) > 1)
  .map((d) => ({ handle: d.handle, layer: d.layer, text: d.display_text, actual: d.actual_measurement, delta: d.mismatch_delta }));

// 3. 按 (layer, pattern, color) 拆分组后再分别做 HATCH 布尔并集去重（防止同一图层不同填充图纹混淆不同材质！）
const allHatches = doc.entities({ type: "HATCH", layer: HATCH_LAYERS, bbox });
const groups = {};
for (const h of allHatches) {
  const key = `${h.layer} :: ${h.hatch?.pattern?.name || "?"} :: aci=${h.color}`;
  if (!groups[key]) groups[key] = { raw_area: 0, items: [] };
  groups[key].raw_area += h.area || 0;
  groups[key].items.push(h);
}
const hatchSummary = {};
for (const [key, g] of Object.entries(groups)) {
  const unioned = g.items.length > 0 ? cad.booleanPolygons("union", g.items, []) : { polygons: [], area: 0, perimeter: 0 };
  hatchSummary[key] = {
    count: g.items.length,
    raw_area: g.raw_area,
    dedup_area: unioned.area,
    dedup_perimeter: unioned.perimeter,
    overlap_ratio: unioned.area > 0 ? g.raw_area / unioned.area : 1,
  };
}

// 4. 墙体/饰面线段几何拆解（剔除 <=350mm 封口短线 + 合并共线重叠 + 识别 [40,350]mm 双线 + 比对跨层贴合）
const wallSegs = doc.segmentRelations({
  layer: WALL_LAYERS,
  parallel_gap: [40, 350],
  max_cap_len: 350,
  bbox,
});
const finishSegs = FINISH_LAYERS.length > 0 ? doc.segmentRelations({
  layer: FINISH_LAYERS,
  against_layer: WALL_LAYERS,
  parallel_gap: [10, 200],
  max_cap_len: 200,
  against_max_gap: 350,
  bbox,
}) : null;

return {
  units: summary.units,
  insunits_code: summary.insunits_code,
  layouts: summary.layouts.map((l) => l.name),
  selected_vp: targetVp ? { layout: targetVp.layout, scale: targetVp.scale_ratio, bbox, frozen_layers: targetVp.frozen_layers_in_vp.length } : { bbox },
  fake_dim_count: fakeDims.length,
  fake_dims_sample: fakeDims.slice(0, 10),
  hatchSummary,
  wallSegs,
  finishSegs,
};
```

---

## 四、跨专业可插拔规则卡索引（换场景用哪一套？）

除上述建筑装饰天地墙明细流程外，其他常见专业可按 [`skills/maiyulao-cad/references/qto-workflow.md`](../skills/maiyulao-cad/references/qto-workflow.md) 的对应卡片切换口径：

| 专业场景 | 核心调用原语 | 关键避坑重点 |
|---|---|---|
| **建筑装饰 / 天地墙**（卡片 A） | `(layer, pattern, color)` 分组 `booleanPolygons` + 范围线交集 + `segmentRelations()` | 同层混装多图纹材质拆组、含踢脚单价 vs 面积区分、卫生间隔断不按全层高、明确国标/RICS/DIN 扣洞规则 |
| **机电安装 MEP**（卡片 B） | `doc.inserts()` + `cad.measure({ only: "blocks" })` + `segmentRelations()` 管道/双线矩形风管中心线 | 扣减图例示例块、预警 `0` 层炸开图元漏数、**从系统图/标高说明补算平面图缺失的立管/上翻/预留长度** |
| **土建结构 / 市政园林**（卡片 C） | `doc.viewports()` + `cad.booleanPolygons("union")`（含 `hole` 镂空与 `perimeter`） | 利用 `perimeter` 算路沿石/散水压顶、核验柱/井道在板面中是否镂空、`KL/KZ` 明细表高差对接 |
| **机械 / 钢构 BOM**（卡片 D） | `cad.audit({ domain: "mcad" })` + `doc.inserts()` + `entities({ type: "CIRCLE" })` + 明细栏 | **多视图（主/俯/左）必须按视图框 `bbox` 隔离后再计数与测边长**，与图内 BOM 明细表逐项对账 |

---

## 五、参考依据与规范来源

- **国家标准与计价规范**：`GB/T 50854-2024`（房屋建筑与装饰工程工程量计算标准）、`GB/T 50500-2024`（建设工程工程量清单计价标准）
- **国际算量与 BIM 准则**：`buildingSMART IFC 4.3`（`IfcRelSpaceBoundary` 1st/2nd-level 空间边界定义）、`RICS NRM2`（New Rules of Measurement 2）、`DIN 18350 VOB/C`
- **CAD 理解与几何拓扑修复参考**：`PlanCaliber`（DCEL 四步拓扑修复与短边/重叠清理思路）、`ArchCAD-400K`（NeurIPS 2025）、`SegCAD`、`Topological Healing` 等工程图纸解析实践
