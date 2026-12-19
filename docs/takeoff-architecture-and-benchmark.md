# 2D 语义算量架构方案、核心选型论证与国内外统一评测基准

> **状态**：架构 RFC 与评测基线落盘文档（对应 [Issue #209](https://github.com/daugf2527/maiyulao-cad/issues/209)，衔接 [Issue #203](https://github.com/daugf2527/maiyulao-cad/issues/203)、[Issue #132](https://github.com/daugf2527/maiyulao-cad/issues/132)）
> **许可红线**：本项目遵循 MIT 协议；所有引入库与参考算法严格限定 **MIT / Apache-2.0 / CC BY 4.0**，严禁引入任何 AGPL 代码。

---

## 一、核心背景：为什么必须升级「2D 语义算量」

在国内外 22 张多专业真实图纸（含国产水电/市政/机电工程脏图与海外公制/英制建筑、市政、机械图）摸底测试中，现有 `v11.6.0` 几何统计内核暴露出四类结构性瓶颈：

1. **单位/比例死锁**：`src/dimensions_scale.rs` 采用硬编码 `if/else` 决策树。当遇到国产图高频出现的 `$INSUNITS=0 + DIMLFAC=10`（即使几十个标注高度一致、`spread=0.0`）或英制模板画公制图（`$INSUNITS=Inches`）时，大量图纸直接返回 `net_area_m2 = None` 或产生单位错配。
2. **0 层炸开图元与匿名块盲区**：国内施工图常将 90%+ 实体堆在 `0` 层或按线宽命名图层（如 `细实线0.09`），块名为无语义编号（如 `121`、`dfd`）或已炸开为普通线段；同时绿化树叶、装饰子块容易造成数千倍噪音。
3. **房间闭环易漏气与表格未对账**：#203 已验证剔除 `Axes` 轴网接缝可大幅提升房间面积精度，但遇到敞开门洞、斜墙门洞时闭环仍会漏气；平面几何量与图内明细表/参数表尚未自动交叉核验。
4. **工程交付链路缺首尾两环**：前端读不了工程招标/蓝图占比近半的**矢量 PDF**；后端只能导出静态扁平 CSV，缺造价复核刚需的**多 Sheet、带活公式、可溯源 `.xlsx` 底稿**。

---

## 二、四个 Rust 算量原语设计（吸纳 `ajflow/pdf2takeoff` Apache-2.0 算法）

经完整源码剖析 [`ajflow/pdf2takeoff`](https://github.com/ajflow/pdf2takeoff)（Apache-2.0）核心引擎，其零 ML、纯确定性算法可直接迁移至 `maiyulao-cad` 的 4 个 Rust 原语中：

### 原语 1：多源比例投票 + 共识诊断（升级 `src/dimensions_scale.rs`）

借鉴 `scale.ts` + `dimensions.ts` + `viewports.ts`：

1. **统一 `ScaleVote` 加权投票池**：将所有证据统一折算为比例选票，不再由单一头字段一票否决：
   - 图签/文字比例（`1:100`、`比例 1:500`、英制 `1/4" = 1'-0"` / `1" = 20'`、`FULL/HALF SIZE`），配合 ISO 5455 优先比例吸附（`1,2,5×10^n` + `25/250/48/96`）与最长 token span 去重；
   - **实测标注见证 + 标高去噪（`dimensionScale`）**：提取两端由界线/斜线/箭头闭合的真标注线；**关键去噪规则——相同绘制长度却对应不同数值的是标高/层高标签（如 `2930 C.L`），直接剔除不参与投票**；要求 `≥ 3` 票一致且支持度 `≥ 2×` 次优组才生效，天然防止多比例视口误判；
   - **图形比例尺解析**：识别总图常见分段比例尺（如 `0—50—100—200m`）刻度间距与绘制长度比值；
   - `$INSUNITS` / `DIMLFAC` / `DIMPOST` 作为带权选票参与共识。
2. **±2% 共识聚类 + 冲突根因诊断（`diagnoseFactor`）**：当两组高权选票冲突时，按比值直接归因：`×10 / ×1000`（mm/cm/m 单位错位）、`×12`（in/ft 错位）、`×2 / ×√2`（A1 缩印 A3）、`×6`（标注 `1200` 误读成 `1:200`）。
3. **物理常识复核（`doorWidthCheck` 扩展）**：检验识别到的门洞宽度是否落在 `[0.6m, 1.3m]` 物理区间，异常时自动反推 `×25.4`（假 `Inches` 头）或 `×10/×1000` 错位。
4. **`NTS / NOT TO SCALE` 显式弃权**：明确标注无比例且无标注/比例尺支撑时坚决拒答，确保幻觉率 `= 0%`。
5. **多比例视口作用域（`viewports.ts`）**：支持按视口/详图多边形覆盖全局比例。

### 原语 2：图例驱动 + 矢量几何自动计数（专治 0 层炸开图元与匿名块）

借鉴 `scan-vector.ts`（纯矢量精确匹配，零 ML、零光栅）：

1. **长结构线预过滤**：聚类前过滤 `max(w, h) > max_symbol_size` 的墙线、轴网、管线、引线，**紧贴墙体或管线的符号依然独立分离**（攻克传统光栅 CV 盲区）。
2. **绘制顺序 / 句柄邻域约束的 Union-Find 聚类**：两条短图元仅在空间相近（`<= JOIN_PT`）**且**属于同一 Form XObject / 绘制顺序或句柄差 `<= ORDER_GAP`（如 4）时合并，避免符号与恰好擦边的导线粘连；合并后外包盒超出符号尺寸上限的簇（剖面填充、文字轮廓）自动剔除。
3. **对角线归一化 + D4 八对称双向 Chamfer + 单点最坏距离硬否决**：
   - 在 `size_band`（默认 `[0.6, 1.6]`）内缩放到模板对角线长度，先按宽高比（含旋转 90°）快速剪枝；
   - 测试 D4 群 8 种正交旋转/镜像，计算**双向 Chamfer 距离**；
   - **单点硬否决（`3 * tol`）**：只要任意一个采样点偏离超限即返回 `∞`，防止「多一笔/少一笔」的相似图例（如应急灯 vs 普通灯）被均值稀释误计；
   - 底层空间索引复用已有 `rstar` R-Tree。
4. **图例表联动闭环**：块名统计（快路径）→ 图例表（`图例 | 名称`）自动抽模板 → 矢量 D4 扫全图补齐炸开/匿名块 → **自动扣减图例框内模板自身**。

### 原语 3：矢量门洞桥接 + 轴网接缝剔除（补齐 #203 房间/分区闭环）

借鉴 `fill-vector.ts` + `room-labels.ts`：

1. **任意角度矢量门洞桥接（`doorBridges`）**：
   - 取非虚线、长度 `>= MIN_WALL_PT` 的直线墙段，构建端点度数表，提取度数 `= 1` 的自由墙端及外指切向；
   - **规则 A（端对端）**：两个自由墙端间距 `<= 1.0m`（按校准比例）且相向夹角 `<= 15°` → 生成虚拟桥接线（斜墙同样生效）；
   - **规则 B（拐角门洞，粗线射向粗墙）**：仅允许重墙线（`lineWidth >= HEAVY_PT`）沿切向射向另一面重墙侧边，禁止细家具线误封房间；
   - 桥接线与 #203 轴网接缝剔除结果一起喂入现有 `geo-polygonize-core` / `i_overlay` 成环管线。
2. **中英多语房间名优先级词典**：整词归一化 + 类别优先级（`卫生间 > 卧室 > 厨房 > 储藏 > 客餐厅 > 走廊 > 其他`）+ 歧义排除（英文 `Lavatory` 不作独立卫生间；中文补齐 `配电间/风井/楼梯间/设备房` 等强特征词）。

### 原语 4：平面与工程表交叉核验 + 带公式可溯源交付

- 自动对账图内明细表（建筑房间表、门窗表）与工程参数表（如 `断面面积 × 进尺 = 方量`、炮孔/构件总数 vs 平面计数），标红差异项；
- 每条算量结果强制携带 `evidence: { layer, handle, bbox, scale_source, confidence }`；
- 输出多 Sheet、带活公式的 `.xlsx` 造价复核底稿。

---

## 三、选型深度论证：为什么要新增 `hayro` 和 `rust_xlsxwriter`？

现有 `rust/cadpeek_rs/Cargo.toml`（`rust-version = "1.92"`）已集成纯 Rust 几何与数据栈：`acadrust`、`i_overlay 9.3`、`cavalier_contours 0.9`、`rstar 0.14`、`petgraph 0.8.3`、`geo 0.33.1`、`geo-polygonize-core 1.3`、`kurbo 0.13.1`、`tiny-skia 0.12`、`krilla 0.8.2`、`lopdf 0.42`、`calamine 0.40`、`zip 9.1`。

### 1. 为什么要新增 `hayro`（首选 `hayro-syntax` + `hayro-interpret`，光栅 `hayro` 做可选 feature）？

| 维度 | 核验事实与选型理由 |
|---|---|
| **真实格式缺口** | 一线工程招投标与设计院交付中，矢量 PDF 与 DWG 几乎呈 **1:1 分布**（实测多专业大型工程归档包中 PDF 占 ~47%）。当前仓库里的 `krilla` 和 `lopdf` 全部用于 **`src/pdf_export*.rs`（PDF 导出）**，**PDF 输入解析能力目前为 0**。 |
| **为什么不能用已有 `lopdf`** | `lopdf` 是低层 PDF 对象/流读写库（适合给 `krilla` 输出补 OCG 图层），不含图形状态机。工程 PDF 算量必须正确解释嵌套 CTM 矩阵栈、Form XObject（`/Do`）、裁剪路径、线宽/虚线、CJK CMap/ToUnicode 映射，以及 AutoCAD 导出 SHX 字体时写进 `/Annot` 批注里的 **`"AutoCAD SHX Text"`**（否则文字全变死笔画读不到）。手写等于重造半个 PDF 解释器，违背「用库不造轮子」。 |
| **为什么选 `hayro` 而非 Pdfium/MuPDF/Poppler** | ① **纯 Rust + Apache-2.0 / MIT**：零 C/C++ FFI 和外置 `.so/.dll`，保住 `maiyulao-cad`「~21 MB 单文件、跨 Windows/Mac/Linux/Termux 零依赖」的核心优势；② **零生态摩擦**：`hayro`（`0.10.0`，9M+ 下载）与已在 `Cargo.toml` 中的 `krilla` 同由 LaurenzV 维护，MSRV 同为 **`1.92`**，直接复用已有 `kurbo` 和 `rustc-hash`；③ **同业生产验证**：商业/开源同业（如 `cadcraft-rust`）已在矢量 PDF 算量链中实战采用。 |
| **体积控制策略与能力边界** | 默认仅接入 **`hayro-syntax` + `hayro-interpret`**，实现 `Device` trait 直接抽取矢量路径、文字与变换矩阵进入统一 2D IR（无光栅化依赖膨胀）；需要 PDF→PNG 回看自检时再将完整 `hayro`（`vello_cpu`）放到可选 Cargo feature 下实测 `opt-level="z" + lto="fat"` 体积增量。**边界明确**：专打**矢量 PDF（CAD 导出图）**，纯拍照扫描件交外部 OCR/VLM，不往单二进制硬塞重模型。 |

### 2. 为什么要新增 `rust_xlsxwriter`？

| 维度 | 核验事实与选型理由 |
|---|---|
| **当前输出缺口** | 核查源码确认：现有 `calamine 0.40` 是**只读库**（仅用于 `src/advanced_tables.rs` 读取 DWG 内嵌 OLE2 表格），输出端只有 `src/batch_frames/csv_export.rs` 导出的扁平 `blocks.csv` / `layers.csv`，**写 `.xlsx` 能力目前为 0**。 |
| **为什么 CSV / JSON 交不了差** | 造价员和审图复核不信任静态死数字，需要：① **带活公式的计算底稿**（`=SUM()`、`=B2*C2`、跨 Sheet 引用），调单价或剔除某项自动重算；② **多 Sheet 分层审计结构**（汇总表 / 房间面积明细 / 构件图例计数 / 溯源证据表：图层+句柄+坐标+置信度 + 低置信度条件标黄）；③ **彻底消灭 Windows Excel/WPS 打开 UTF-8 CSV 的中文乱码**。 |
| **为什么选 `rust_xlsxwriter`（`0.106.0`，MIT/Apache-2.0）** | ① 纯 Rust、零 Python 依赖、MSRV `1.88`（低于项目 `1.92`）、9M+ 下载；② **几乎零新增依赖树**：其唯一必选非可选依赖是 `zip`，而 `Cargo.toml` **已引入 `zip = "9.1"`**；③ 支持常量内存流式写入、原生公式、合并表头与条件格式。 |

---

## 四、考卷层论证：为什么要合建「国内外三合一算量基准」？

阶段 1 通关门禁是 **「相对商业软件算量误差 ≤ 5%，且无比例图纸幻觉率 = 0%」**。任何单一数据集都有明显盲区，必须用三层互补基准交叉锁死，防止「刷分过拟合」或「只过洁净图、上工地就崩」：

| 考卷层级 | 来源与许可 | 不可替代的考察维度 | 单用它的盲区（为何缺一不可） |
|---|---|---|---|
| **Tier 1：`ScaledDrawingBench v0.1`**（国外基准，200 张 PDF / 2,040 题，seed `20261018`；本地快速门禁使用官方 5 张 `sample` / 50 题） | 数据 **CC BY 4.0** / 脚本 **Apache-2.0**（按需下载/生成，不入主库） | ① 检验 **矢量 PDF 管线（`hayro-interpret`）**；② 覆盖 5 种国际比例制式（`1:N` / 英制建筑 / 工程比例 / 比例尺 / 纯标注）、90° 旋转、RevA/B 变更对比；③ 含 **`NTS` 不可答题专门测防编造幻觉率**；④ 可与 `pdf2takeoff`（矢量半区 `99.8%` / `0` 幻觉）客观对标 | 其 README 明确承认：属程序合成洁净图，符号不贴墙、无中文脏层/脏字体/匿名块，考满分不代表真实工程能用 |
| **Tier 2：`tests/fixtures/public_dwgs/canteen.dwg`**（公开建筑 DWG 真值） | 仓库已有公开样例 | 检验 **DWG 原生建筑语义算量**：剔除 `Axes` 轴网接缝合环（#203）、开放分区多对一合并、图内 `grid_tables` 面积表与座椅块数双向自动对账 | 单一规整公制建筑图，图层清晰、单位正确、无炸开符号 |
| **Tier 3a：6 类国产脏图合成脱敏最小复现集**（`tests/fixtures/takeoff_bench/`） | 本仓自建，MIT，可公开入 CI | 把真实国产一线毒图拆成 6 个确定性真值用例：① `$INSUNITS=0 + DIMLFAC=10` 死锁；② 假 `$INSUNITS=Inches` 公制图；③ `0` 层炸开贴墙符号 + 图例表；④ 敞开门洞 + 45° 斜墙房间；⑤ `Axes` 切分房间 + 内嵌面积表；⑥ `SCALE: NTS` 无比例防幻觉陷阱 | 合成最小用例不能替代 10 MB+ 真实多专业复杂工程图的内存与长尾异常 |
| **Tier 3b：私有本地真实工程回归集**（通过 `--private-manifest` 挂载） | 仅存本地，**严禁入公开仓** | 用真实国产多专业施工图（DWG + PDF + 真实工程量清单）做上线前压测，检验 99% `0` 层、图形比例尺、匿名块、非建筑公式表与大图耗时 | 含项目敏感信息，不可公开传播，须与 Tier 1/2/3a 配合 |

### 统一评分口径

- **数值题（比例 / 长度 / 面积 / 周长 / 标注）**：`Within 2%`、`Within 5%`（阶段 1 过关线）、`MAPE`；
- **计数题（构件 / 图例符号 / 家具）**：`Exact Match`；
- **防编造硬红线**：`NTS` / 无比例题 **`Hallucination Rate == 0%`**（算不准宁可标 `uncalibrated` + 给诊断原因，绝不瞎编数字）；
- **可溯源率**：每条算量项必须带 `layer / handle / bbox / scale_source / confidence`。

---

## 五、评测基线运行方式与 `v11.6.0` 实测摸底分

### 1. 一键复跑命令

```bash
# 生成/刷新 6 类公开脱敏脏图 DXF
.venv/bin/python scripts/eval/make_takeoff_fixtures.py

# 跑公开三层基线（Tier 1 ScaledDrawingBench + Tier 2 公开 DWG + Tier 3a 脱敏脏图）
.venv/bin/python scripts/eval/takeoff_baseline.py \
  --bin <path/to/maiyulao-cad> \
  --sdb-dir outputs/takeoff-bench/sdb-sample \
  --out-json outputs/takeoff-bench/baseline.json \
  --out-md outputs/takeoff-bench/baseline.md

# 可选：追加本地私有真图回归（清单文件仅存本地 outputs/，严禁入库）
.venv/bin/python scripts/eval/takeoff_baseline.py \
  --bin <path/to/maiyulao-cad> \
  --private-manifest outputs/takeoff-bench/private_manifest.json
```

### 2. `v11.6.0` 官方发行二进制实测基线（2026-12-19）

- **被测版本**：`maiyulao-cad 11.6.0-pure-rust-acadrust-0.6.9`（Linux x86_64 官方 Release，23.66 MiB）

| 考卷层级 | 测试范围 | 有效作答 | Within 2% | Within 5% / Exact | 幻觉率 (NTS) | 核心短板实证 |
|---|---|---:|---:|---:|---:|---|
| **Tier 1：`ScaledDrawingBench`** | 5 PDF / 51 题（sample） | 0/51 | 0.0% | **0.0%** | 0/0 | `UNSUPPORTED_FORMAT`（缺 `hayro-interpret` 矢量 PDF 管线） |
| **Tier 2a：`canteen.dwg`** | 36 房间真值 + 208 座椅对账 | 36/36 | 13.9% (5/36) | **16.7% (6/36)**（MAPE 83.87%） | n/a | `Axes` 轴网把大房间切成 ~18m² 网格块（#203），敞开门洞致邻房串漏；无表/图自动对账 |
| **Tier 2b：海外公开 DWG** | 4 张英制/公制 DWG 标定健康度 | 2/4 | — | **50.0%** 标定通过 | n/a | 两张英制图 `verified`；两张无标注公制图退回 `uncalibrated` |
| **Tier 3a：6 类脱敏合成脏图** | 6 DXF / 12 可答题 + 1 NTS | 7/12 | 16.7% (2/12) | **16.7% (2/12)** | **0/1 (0%)** | 仅 0 层闭合外框面积（80m²）、标准块计数（10/10）与 NTS 弃权通过；其余 10 题精准暴露 4 大原语缺口 |
| **Tier 3b：本地私有国产真图（脱敏汇总）** | 7 DWG（0.9–23.1 MB）+ 3 矢量 PDF | DWG 解析 7/7 | — | DWG 有效标定 **14.3% (1/7)** / PDF **0.0% (0/3)** | n/a | 6/7 真图 `uncalibrated / net_m2=None`（最高 0 层占比 **99.2%**），3/3 PDF 全拒；23 MB 大图解析耗时 55.7s |

### 3. Tier 3a 逐题失败映射（每条 `FAIL` 对应 1 个待落地原语）

| 用例 | 对应原语 | 题型 | 真值 | `v11.6.0` 实测 | 误差 / 结论 |
|---|---|---|---|---|---|
| `T3A-01` `$INSUNITS=0 + DIMLFAC=10` | 原语 1（比例共识） | 比例 / 面积 / 周长 | `0.01` / `24.0m²` / `20.0m` | 全 `None` | **FAIL**（复现 `dimensions_scale.rs:2258` 死锁） |
| `T3A-02` 假 `$INSUNITS=Inches` 公制图 | 原语 1（物理常识校验） | 比例 / 面积 | `0.001` / `20.0m²` | `0.0254` / `12903.2m²` | **FAIL**（盲信 Inches 放大 **645×**） |
| `T3A-03` 100% 0 层炸开符号 + 图例表 | 原语 2（矢量 D4 计数） | 外框面积 / 烟感 / 筒灯 | `80.0m²` / `6` / `4` | `80.0m²` / `0` / `0` | 面积 **PASS**，炸开符号计数 **FAIL** |
| `T3A-04` 900mm 敞开门洞 + 45° 斜墙 | 原语 3（矢量门洞桥接） | 面积 | `28.0m²` | `None`（0 闭环） | **FAIL**（无门槛门洞漏气不成环） |
| `T3A-05` `Axes` 切分房间 + 明细表 | 原语 3 & 4（#203 合并与对账） | 面积 / 块数 / 表差核验 | `48.0m²` / `10` / `-2` | `12.0m²` / `10` / `None` | 块数 **PASS**，面积误差 `-75%` **FAIL**，对账 **FAIL** |
| `T3A-06` `SCALE: NTS` 无比例陷阱 | 原语 1（诚实弃权门禁） | 面积 | `unanswerable` | `None` | **PASS**（幻觉率 `0%`，后续迭代必须守住） |

