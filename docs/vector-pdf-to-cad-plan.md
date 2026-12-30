# 矢量 `PDF -> CAD` 与三入口统一主干实施方案（经独立证伪评审定版）

> 状态：历史设计文档（基线 `main @ 08b499e`，`v12.1.0` + `#378..#388`）；核心管线已在 `pdf_ingest` 与 `cad.importPdf()` 落地。
> 上游依赖核实：`hayro-interpret` crates.io 最新版为 `0.10.0`（2026-12-07 更新）；参考算法源为 `mlightcad/cad-viewer/packages/cad-pdf-plugin`（MIT，与本仓库 `AGPL-3.0-only` 兼容）。

---

## 一、核心原则：三入口统一主干（控制面统一，数据面不绕弯）

**扫描 / 图片 PDF 不进 CAD 几何内核**，直接返回结构化信号交由多模态 VLM 识别；本仓库**只处理 CAD 导出的矢量 PDF**。

```text
  空白从 0 新建 ──► cad.Drawing() / Sketch / ConstructionIR ──┐
  历史 DWG/DXF  ──► doc_loader (acadrust Reader)            ──┼──► 唯一数据主干: acadrust::CadDocument
  矢量 PDF      ──► pdf_ingest (hayro-interpret)            ──┘          │
  扫描/混合 PDF ──► RASTER_ONLY / HYBRID_RASTER 短路返回                  ├── 只读分析: inspect/query/measure/audit/diff/render
                    (handoff_to_vlm: true, 交 VLM)                       ├── 续写编辑: cad.edit (Rust 直改保句柄)
                                                                         └── 写盘门禁: writeback::publish_document_checked
```

### 契约拍板
1. **控制面统一 `cad_eval`（JSVM）**：严守 `AGENTS.md` 7 个正交 CLI 动词，不新增第 8 个顶层子命令。
2. **绝不把大 PDF/DWG 反编译进 64 MiB QuickJS 堆**：`cad.importPdf` 100% 在 Rust 内核执行（`pdf_ingest -> CadDocument -> publish_document_checked`），零图元经过 JS 堆。
3. **禁止对 `.pdf` 原地 `beginEdit()`（强制显式物化）**：
   - PDF 无持久化 `handle_hex`；切换页码或恢复模式会导致句柄全量重排；
   - `drawing/edit_lossy.rs:956-963` 强制同扩展名写回，且 `writeback/mod.rs:437` 仅允许 `.dwg/.dxf`；
   - `health_annotate.rs:1770-1777` 对 `.pdf` 显式返回 `UnsupportedFormat`。
   - **正确流程**：
     - 只读：`cad.open("in.pdf")` 及 6 个只读动词直接透明读取；
     - 续写：`cad.importPdf("in.pdf", "base.dxf", { page?, scale?, allowPartialHybrid? })`（推荐默认 `AC1027` `.dxf`，`doc.saveAs()` 复用同一套 native 写入）→ `cad.open("base.dxf").beginEdit()` 汇入历史 DWG 续写同一条跑道。
4. **默认比例与输出格式契约**：
   - `importPdf` 默认输出单页进 `*Model_Space`（`DxfVersion::AC1027`），避免多页图集封面无比例污染正文 `$INSUNITS`；
   - `scale: "auto"`（默认）：仅当当前页解析出明确且非 `NTS` 比例时乘以比例并设 `$INSUNITS = 4`（mm），否则保持纸面 mm 且 `$INSUNITS = 0`（unitless）；
   - `scale: "paper"`：强制 1:1 纸面 mm，`$INSUNITS = 0`；
   - `scale: number`：显式缩放系数，`$INSUNITS = 4`。
   - 推荐默认 `.dxf` (`AC1027`) 以规避 `acadrust#312` 复杂二进制 `.dwg` 写盘脆弱点；传 `.dwg` 时同样经过写后重读守恒校验。

---

## 二、独立证伪评审揪出的硬伤与现网真 Bug（`main @ 08b499e`）

### 1. 已证实的结构性硬伤（必须规避）
- **硬伤 #1：`DrawMode::Fill` 直接改 `SOLID HATCH` 会打崩 `measure --rooms`**
  - `rust/cadpeek_rs/src/domains/aec_rooms.rs:956-964` 只消费 `LINE` / `LWPOLYLINE` / `POLYLINE*`，**完全跳过 `HATCH`**；
  - 现有单测 `pdf_ingest_metric_1_to_100_calibrates_and_extracts_exact_room`（`pdf_ingest.rs:1539-1595`）墙体正是用 PDF `re f`（`DrawMode::Fill`）绘制；
  - 另查出 `pdf_ingest.rs:629` 处理 `DrawMode::FillAndStroke` 时完全丢弃了 `Fill`；
  - **解法**：PR-2 将 `Fill` 升为带外环+内孔 `SOLID HATCH`（`FillAndStroke` 双保）的**同一 PR 内**，同步让 `aec_rooms.rs` 接纳墙体层 `SOLID HATCH` 的 `hatch_paths` 闭合边界环段。
- **硬伤 #2：`hayro-interpret 0.10.0` 的 `Device` 不暴露 Form XObject 边界**
  - `Device` trait 无 Form XObject 回调，`FormXObject` 为 `pub(crate)` 且内部直接拍平到世界坐标；且 AutoCAD/BricsCAD/Revit 导出 PDF 极少保留块结构。
  - **决定**：**砍掉「Form XObject → `Block+Insert`」**，不 fork 上游。未来确需块恢复时，做在通用 `CadDocument -> CadDocument` 几何同构聚类层。

### 2. 现网真 Bug 与安全/精度漏洞
| 编号 | 位置 | 问题 | 修复方向 |
|---|---|---|---|
| B1 | `compiler_host/doc_handle.rs:332`、`compiler_host/mod.rs:1158` | 调 `load_versioned_doc` / `load_cad_doc_cached_typed` 未传 `layout`，导致多页 PDF `Page 2+` 在 `cad_eval` 里静默变空页 | 统一改调 `load_versioned_doc_for_layout` / `load_cad_doc_for_layout_cached` |
| B2 | `pdf_ingest.rs:1158-1175, 1428` | 第 2..N 页 PaperSpace 误乘 `coord_scale`，且整本 `$INSUNITS` 只看第 1 页 | PaperSpace 固定 `1.0`；`importPdf` 单页物化进独立 `*Model_Space` |
| B3 | `doc_loader.rs:1395`、`pdf_ingest.rs:1061` | 无界 `metadata` 放行与 `mmap` 失败回退无界 `std::fs::read` | 单 `File` 句柄 + `MmapOptions::new().len(len)`（上限 256 MiB）+ `(&file).take(LIMIT + 1)` |
| B4 | `hayro-interpret 0.10.0` `Context::save_state()`（`LaurenzV/hayro#1392`） | 无 `q` 栈深度上限，连续 `q` 可致 allocator `abort` 绕过 `catch_unwind` | 解释前增加 content stream 字节上限（64 MiB）+ `q`/`Q` 嵌套深度预检（512） |
| B5 | `pdf_ingest.rs:344-348, 651-658` | `ClipPath` 只做外框相交过滤，长轴线会漏出视口污染 `bbox` | 对轴对齐矩形 `ClipPath` 做 Liang–Barsky / Sutherland–Hodgman 真裁剪 |
| B6 | `pdf_ingest.rs:960-976` | 全写 `Color::from_rgb`，纯黑线在深色 CAD 背景不可见；若误把白遮罩 `Fill` 映射为 `ACI 7`，白底会变黑块盖死字 | 仅将近黑（`<=15`）**Stroke/Text** 重映射为 `ACI 7`；严禁重映射 `Fill` / 白遮罩 |
| B7 | `pdf_ingest.rs:736, 1418` | `is_raster_only` 漏判「扫描底图 + 矢量图框/电子签章」混合 PDF | 统计变换后单位正方形裁剪覆盖率 `raster_coverage_ratio`，`>=0.50` 且低矢量密度默认拒导出并报 `HYBRID_RASTER_HANDOFF_TO_VLM` |
| B8 | `pdf_ingest.rs:1143` | `is_stroked_text_suspected` 在 `scale_ratio.is_some()` 时短路返回 `false` | 删除该短路条件 |
| B9 | `pdf_ingest.rs:886-898` | `width_factor` 依赖手写字符宽度魔法表 `estimate_glyph_advance_mm` | 改用字形 CTM 横纵缩放比 `sx / sy`（`|ratio - 1.0| > 0.02` 才写入） |

---

## 三、收敛后的 3-PR 落地路线（已砍掉返工与低 ROI 项）

- **已合并**：将原「先折线拟样条/双圆弧」与「原生 `BezPath` 解析」合二为一（直接基于 `hayro` 给出的 `kurbo::BezPath` 一步到位，零返工）。
- **已砍掉**：Form XObject 归块、内核手写 SHX 轮廓 OCR（改为导出 `stroked_text_rois` BBox 给 VLM 识字再 `EditTransaction` 回填）。
- **已解耦延后**：图案 `HATCH` 反演易误伤楼梯踏步/百叶窗/格栅，与虚线合并拆开，待真实语料测完误报率后再决定是否立项（且仅作默认关闭开关）。

### PR-1：安全护栏 + 多页/VLM 分流修复 + `cad.importPdf` / `doc.saveAs` 主干打通
- **状态**：实施中（分支 `feat/pdf-import-pr1`）。
- **改动**：
  - 新增 `rust/cadpeek_rs/src/pdf_guard.rs`（有界 `mmap`/`take`、`q`/`Q` 栈预检、Liang–Barsky / Sutherland–Hodgman 裁剪、墨色判断、图像覆盖面积）；
  - 新增 `rust/cadpeek_rs/src/compiler_host/pdf_import.rs`（`importPdf` 与 `saveAs`，直通 `writeback::publish_document_checked` + 提升为 `pub(crate)` 的 `drawing::validation::verify`）；
  - 修复 `doc_loader.rs`、`pdf_ingest.rs`、`compiler_host/doc_handle.rs`、`compiler_host/mod.rs`、`cad_stdlib.js`、`scripts/eval/agent_ab/compiler.d.ts`（含 `.pdf` `beginEdit()` 拒绝引导与上述 B1–B9 全部修复）。
- **验收与反例测试**：
  - `10_000` 层未闭合 `q` 流毫秒级返回 `ResourceLimit` 不 abort；
  - benign `q` 出现在 `(...)` / `<...>` / `%` / `/Name` 中不误报；
  - 混合 PDF（全页栅格 + 小矢量章 + `"SCALE 1:100"`）拒绝静默导出并返回 `HYBRID_RASTER_HANDOFF_TO_VLM`，传 `{ allowPartialHybrid: true }` 可显式导出；
  - 白遮罩 `Fill` 保持 TrueColor 白（非 `ACI 7`），黑描边/文字映射为 `ACI 7`；
  - 跨 `ClipPath` 视口长线精确裁断在视口 `bbox` 内；
  - `is_stroked_text_suspected` 在有 `scale_ratio` 时仍检出炸碎文字；
  - 多页 PDF 第 2 页（封面无比例、第 2 页 `1:100`）：`cad.open(pdf, { layout: "Page 2" })` 正常返图、`beginEdit()` 报 `UNSUPPORTED_FORMAT`、`cad.importPdf(pdf, outDxf, { page: 2 })` 输出 `$INSUNITS = 4` 且后续 `cad.open(outDxf).beginEdit()` 无损续写闭环。

### PR-2：原生 `BezPath` 精确曲线提取 + 带孔 `SOLID HATCH`（含 `aec_rooms` 跨管线守恒）
- **改动**：
  - 直接在 `kurbo::BezPath` 上解析：① 圆/圆弧 → 原生 `Circle` / `Arc`；② 仿射拉伸椭圆/椭圆弧 → 原生 `Ellipse`；③ 光滑三次贝塞尔链 → Clamped Cubic `Spline`（可选 `curveMode: "native" | "biarc"` 复用 `cad-kernel::curves::biarc`）；
  - `DrawMode::Fill`（含外环+内孔）→ 原生 `SOLID HATCH`；`DrawMode::FillAndStroke` → `SOLID HATCH` + 边界轮廓；
  - **跨管线同步**：`domains/aec_rooms.rs:956` 接纳墙体层 `SOLID HATCH` 的 `hatch_paths` 闭合边界环段。
- **验收与反例测试**：
  - 现有 `20.0 m²` 房间单测及带洞剪力墙填充房间测试零回归、`bbox` 守恒；
  - 含圆孔实心填充板导出为 1 个带 2 条 loop 的 `SOLID HATCH`；
  - 旋转椭圆弧与自由三次样条写回 DXF/DWG 经 `validation::verify` Hausdorff 误差 `< 1e-3 mm`；
  - 用商业 CAD 无头裁判复核真实矢量 PDF 转出的 `.dxf` / `.dwg`。

### PR-3：通用 `CadDocument -> CadDocument` 共线碎虚线重建 + 炸碎文字 ROI 导出
- **改动**：
  - 独立通用 Pass（供 `importPdf(..., { mode: "recover" })` 与炸碎历史 DWG 复用）：按图层/颜色/线宽分桶，角度-截距聚类共线碎线段，校验周期性 `dash-gap` 节律且不跨越横向 T 型交点后合并为 `DASHED` / `CENTER` / `HIDDEN` `Line`；
  - `stroked_text_suspected == true` 时利用 `rstar` 空间聚类输出 `stroked_text_rois: [{ bbox, stroke_count }]` 供 VLM 局部裁图识字并回填。
- **验收与反例测试**：
  - 100 段共线碎轴线合并为 1 条 `CENTER` 轴线，实体数下降 `>95%`，端点零漂移；
  - **反例**：并排楼梯踏步、双线墙短端头、隔门洞共线实墙严禁误合并。

---

## 四、待核实外部事项
1. **`acadrust#312` 风险面**：PR-2 大批量 `SOLID HATCH` + Clamped `Spline` + TrueColor 写出 `.dwg` 后，除 `validation::verify` 自写自读外，需用商业 CAD 无头裁判真机 `AUDIT` 核验。
2. **`hayro#1690`（OCMD `/VE` 与内联字典）**：关注 `hayro-interpret` 后续版本发布（截至 2026-12-23 crates.io 最新仍为 `0.10.0`），发布含 `#1691`/`#1740`/`#1392` 修复的新版后按需升级（本地流预检护栏保留）。
3. **真实语料图案填充炸碎占比**：后续用代表性建筑矢量 PDF 语料实测散线反演收益与楼梯/格栅误报率，再决定是否另立 `recoverPatternHatches` 实验 PR。

### 自家分层 PDF 的算量副本

从可信源图用新版默认分层导出，再用实际出图比例调用
`cad.importPdf("model.pdf", "takeoff.dwg", {scale, separateDimensions: true})`。
仅在显式开启时，导入器将带有 `MaiyulaoDimensionV1` 标记的尺寸图形放到新建的非打印层。
返回的 `dimension_nonplot_layer` 是实际层名。默认算量和打印跳过该层，显式选该层或在算量时传入
`include_nonplot_layers: true` 可复核。尺寸仍是线、填充和文字，不能联动。
保留原 DWG 和完整 PDF 供编辑和打印。默认导入继续沿用原图层。

标记只记录绘制来源，任何 PDF 作者都可以写入，不能据此认证来源。
关闭 PDF 图层或图层写入失败时没有标记。旧文件、第三方重写和裁剪也可能丢失部分或全部标记。
返回 null 代表没有分离，不能据此判定页面没有尺寸。算量前还要核对源图、比例和导入完整性。

### 复核原图中重合的直线

同一位置可能有多条不同构件的投影边。需要逐笔核对时，可在上述导入选项中另加
`preserveCoincidentLines: true`，按 PDF 中实际绘出的直线逐条导入。
这个开关独立于尺寸分层，默认关闭。它只关闭直线去重，保留原来的页面裁剪、图元数量上限、
圆点和文字去重。需要逐笔复核时使用默认 visual 模式，recover 仍可能合并虚线。
若 PDF 作者在同一位置反复描画同一条线，逐笔导入也会重复计长。请与原 DWG 的分层长度比对。

### 按原图元身份回读可信的分层 PDF

```js
const plot = cad.render("original.dwg", "model.pdf", {layout:"Model"});
const scale = plot.pages[0].model_mm_per_paper_mm;
if (!(scale > 0)) throw new Error("模型比例未知");
const copy = cad.importPdf("model.pdf", "copy.dwg", {scale, useSourceIdentity:true});
if (copy.truncated_entities || copy.unattributed_entities || !copy.source_entities) {
  throw new Error("来源不完整，请核对原图");
}
return copy;
```

分层出图用 `MaiyulaoOriginV1` 标记原始类型、一次放置的实例编号和绘制片段。
同层同位置的两个实例可以分别计长。同一来源同一片段再次画出相同直线时，仍沿用原有的图形去重规则。
`preserveCoincidentLines` 显式开启时优先保留每笔直线。旧的尺寸标记仍可单独使用。
不启用 `separateDimensions` 时，来源标记不会把尺寸挪到非打印层。

导入默认忽略来源。只对可信的本程序输出开启 `useSourceIdentity`，支持 visual 和 recover 两种模式。
已识别的非法字段、冲突类型及未配对标记会中止转换。缺标记的对象照常导入。
`source_entities` 和 `unattributed_entities` 分别统计结构恢复前有、无来源的矢量和文字对象数，不含底图。
recover 将 SHX 文字、尺寸、虚线和每个恢复图块实例所用的片段归到输出对象的持久 ID，写入独立的 `MAIYULAO_PDF_PARENTS_V1` XRECORD。
用 `doc.rawEntities({lineage:true})` 或 `doc.lineage({id})` 查看 `pdf_origins`。混合输入的 `unmarked_inputs` 标明其中缺标记的数量。
`query --origin-index --returned` 的 `scanned` 统计对象，`matched` 统计来源关系，一个对象可对应多个片段。
来源可以伪造或被第三方工具删掉，计数无法证明精度、比例和文件真伪。
无统一比例的布局和多视口可能重复展示同一构件，不用于全图算量。

要按可见图元重建嵌套图块，使用本程序新导出的分层 Model 页面，明确开启两项选项。

```js
const result = cad.importPdf("model.pdf", "placed.dwg", {
  mode: "recover",
  useSourceIdentity: true
});
const report = result.recover_report;
return [report.source_inserts_recovered, report.source_inserts_skipped, report.source_blocks_recovered];
```

页面的 `MaiyulaoPlacementsV1` 记录图元实例与每层放置编号。阵列中的不同格子各有编号。
空标记仍可追踪，但不要求它产生图元。读取时核对解码后的页面指令和放置表摘要，拒绝内容不匹配、层级冲突或图元截断。
摘要只帮助发现陈旧记录，无法认证文件，也不覆盖字体、外部资源或页面裁剪框的变化。
缺少成员或含不支持对象时跳过整个顶层实例。其余可用图形仍会参与常规文字、标注和虚线处理。
有放置表时不额外猜测重复块。旧 PDF 没有放置表，仍按原有路径处理。

`source_inserts_recovered` 和 `source_inserts_skipped` 分别统计已组装和跳过的顶层实例。
`source_blocks_recovered` 包括新建的嵌套定义。总计 `blocks_recovered`、`inserts_recovered` 包含这些结果。
`recovered_blocks` 只列按重复图形推断的模板。每次放置独立建块，成员沿用页面上的位置。
这保留了可见分组，原块名、共享定义、插入变换、动态属性和不可见对象仍需从原图获取。
本规则只覆盖模型空间中属于主文档的放置，不合并跨视口或外参的对象。

输出的 DWG 和 DXF 通过 `MAIYULAO_ORIGIN_V1` 扩展数据保留来源。查询结果
`pdf_origin` 的 `kind` 是原图元类型，`instance` 是本次导出的 32 位十六进制实例编号，
`part` 从 0 开始。再次出图按当前对象和放置位置生成实例编号。它只用于区分本次导出的笔画，
不能跨文件寻址。工程量按原始类型排除尺寸、引线、表格、构造线、射线、文字和填充图案的笔画。
查询仍可查看实际几何长度。填充面积依赖可恢复的边界，散线不能恢复关联填充。
保留原图用于编辑、联动和正式算量。

对原图只记录范围或锚点的网格、图片、形状、公差等对象，回读后也不计显示线长度。
仍能按原始类型区分可测量的三维实体投影。矢量 PDF 保留具有有效正半径的小圆，
共享图形按实际写入的半径和线宽区分。与旧版对照时，细小圆和原先被合并的近似半径可能改变局部像素。
