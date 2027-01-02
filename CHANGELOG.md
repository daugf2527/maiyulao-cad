# Changelog

All notable changes to **卖鱼佬看图王 (Maiyulao CAD, `maiyulao-cad`)** are documented here.

## [Unreleased]

### 新增

- **原地编辑已有样条 (`#818`,SPLINEDIT 部分)**: 编辑操作 `set` 现在可按句柄修改 SPLINE:闭合/打开、反向、拟合点(`fit_point_edits`)、控制点与权重(`control_point_edits`)和拟合公差。编号从 0 起,按该操作执行前的顺序计数。两个已存储的点或权重只有完全相等时才视为同一个。反向直接翻转已存储的曲线,不重新计算(节点末位可能有舍入差异);拟合样条重新拟合若替换了与拟合数据不完全一致的已存储曲线,记入 `degraded_reasons`(`spline_refit_replaced_stored_curve`,`strict` 拒绝);会丢失不均匀节点的闭合/打开,以及打开后两端仍相接的情况,直接拒绝。修改控制点会丢弃拟合数据(`fit_data_dropped`)。不含样条转多段线。

## [14.1.0] - 2027-01-02

本版汇总 `v14.0.0` 之后的 **204 项**合入更新（截至 `6857a241`），重点加固安全边界、跨管线一致性、底层 `acadrust` 升级与脚本沙箱稳定性；未破坏 `v14.0.0` 公开 API。

### 新增

- **网页版 AI 直接在图纸上绘图**: 聊天新增 `draw` 工具, AI 编写 `cad_eval` JavaScript, 在图纸副本上运行; 页面逐个显示新对象作为草稿, 按「保留」后才作为一次修改写入, 可一次撤销。「保留」只写入已经显示的对象; 超过 2000 个对象时, 由页面上的卡片询问能否继续。目前只能在 `Model` 的现有图层上新增对象, 不能移动、修改或删除; 聊天仍需要 Node 辅助程序。
- **`fillet`/`chamfer` 支持多段线端段与圆弧 (`#488`)**: 支持 LINE 与开放 LWPOLYLINE 的端段，结果为一条多段线，保留多段线句柄并删除 LINE；圆角写为 bulge，倒角写为直线段；仅图层不同时可用 `layer` 指定结果图层。`fillet` 另支持 LINE 与 ARC、ARC 与 ARC：两个源对象保留句柄，并新增原生相切 ARC；有多个解时用 `picks` 选择，无法唯一确定时报错。两个对象之间的圆角/倒角也接受法向为 (0,0,-1) 的 LINE、ARC 与 LWPOLYLINE（`-Z` 拉伸），结果写回源对象所在一侧的坐标。含 ARC 的圆角与 LINE 并入多段线时，`layer` 拒绝锁定图层；含 ARC 的尖角（`radius` 为 0）不新增对象，给出 `layer` 会报错。两条 LINE 之间的连接线保持原有行为：`layer` 可为锁定图层，尖角时忽略 `layer`。`compiler.d.ts` 补齐单条多段线写法及 `all`、`layer` 选项。
- **原地编辑已有多段线 (`#818`,PEDIT 部分)**: 编辑操作 `set` 可按句柄修改 LWPOLYLINE 和 2D POLYLINE:闭合/打开、反向、统一宽度、分段宽度、凸度、插入/移动/删除顶点与 PLINEGEN(`vertex_edits`,凸度和宽度随各自线段)。顶点编号从 0 起,按该操作执行前的顺序计数。顶点未带宽度、按默认宽度绘制的 2D POLYLINE,编辑后宽度写到各顶点上,画法不变。关联填充和标注按现有规则跟随,或解除并在 `degraded_reasons` 中报告(`strict` 则拒绝)。不含 PEDIT 拟合/样条曲线平滑、三维多段线和样条(SPLINE)编辑,这些请求会被明确拒绝。
- **网页版聊天可选用 Antigravity**: 除 Claude Code 外, 可在侧栏或聊天中切换到本机安装的 Antigravity (`agy` 1.5.25 及以上的 1.5 版), 使用自己的 Google 登录; 提问、指出位置、绘图草稿等功能相同, 暂不支持网页搜索和 PDF。切换程序会开始新对话。每次提问前先检查 Antigravity 自带的工具已被禁用, 未通过则不发送问题; 这项检查每次会多用一个很小的请求。

### 修复

- **水平 MTEXT 按段落缩进、边距和制表位排版 (`#1395`)**: `\p` 段落格式里的首行缩进 `i`、左边距 `l`、右边距 `r` 和制表位 `t`（含 `x` 按字高计量、`tz` 清空）此前被忽略，制表符（含 DXF 控制码 `^I`）只画成一个空格，编号列表和制表对齐的文字挤在一起。现在首行从左边距加首行缩进起排、续行从左边距起排，换行宽度扣除左右边距，居中和右对齐行落在缩进起点与 `宽度 − 右边距` 之间；制表符跳到下一个显式制表位（居中、右对齐和小数点制表位只量到下一个制表符之前的字段），没有可用制表位时先回到左边距、再按 4 倍字高网格取下一格；未写的段落设置跨 `\P` 沿用，显式 0 或 `tz` 才清除；行尾制表符不增加墨迹。`query` 等输出的 `bbox`、图形范围和 SVG/PNG/PDF 渲染随之变化；纯文本 `text` 字段仍把制表符记为空格，竖排 MTEXT 不受影响。
- **样条拟合 `POLYLINE` 的隐藏控制框不再计入量算 (`#987`)**: 二维与三维样条拟合 `POLYLINE` 的控制框顶点（顶点标志 16，AutoCAD 默认 `SPLFRAME` 0 时不显示）不再计入长度、面积、包围盒、捕捉点、回路/房间量算、标注检查、图框识别、版本比对与查询坐标，只按拟合曲线计算；曲线拟合（70=2）保留全部顶点，只有控制框而没有拟合顶点时照旧按控制框处理。写回的文件仍保留控制框。`diff` 遇到只有隐藏控制框不同（含块内）的对象时，列入 `representation_only_changes` 并说明原因，不算修改。
- **版本比对按三维多段线的可见顶点判断 (`#987`)**: `diff` 此前只按平面包围盒比较三维 `POLYLINE`(含块内),包围盒不变时内部顶点的移动和高度变化会报为未修改。现在逐点比较可见顶点(含 Z),容差与正反向、闭合起点规则同二维多段线;块内部分按固定量化网格比较,与其他块内对象一致,不随 `--tol` 放宽。
- **网页版尺寸、图层与圆弧的细节**: 文字始终水平的标注样式 (`DIMTIH`) 现在按水平显示和放置, 两种宿主一致; 图层和标注样式名按 CAD 规则不区分大小写; 几乎为直线的凸度按直线绘制, 比按圆心计算的圆弧更准确; 含半个表情符号的文字在写入前被拒绝。
- **底层依赖与核心渲染/算量/沙箱加固**:
  - 统一升级 `acadrust` 至 `0.7.0`（含 `#1584` 与 `#1318` 钝角三点角度标注修复，`#1706`）。
  - SVG 导出支持 `RASTERIMAGE` 的 `IMAGECLIP` 边界并以嵌套 `<g clip-path>` 正确合成父级 `XCLIP`/`VPCLIP`（`#1741`）；统一跨空间 `WIPEOUT` 遮挡判定并锁定层 `"0"` 继承棘轮（`#1788`、`#1793`）；预校验带凸度填充环与嵌套关系（`#1791`）。
  - `cad-vm` 改为按平台门控的 `stacker` 栈扩容并收紧解析前嵌套上限至 `256`，迭代化 `Array.prototype.flat` 并有界化 `Error`/`ToString`/`console.dir` 递归（`#1740`）。
  - 统一工作区/MCP 路径解析（含悬空与循环软链）、限定 `measure` 的 `.maiyulao-context.toml` 自动发现边界并防软链逃逸（`#1739`、`#1795`），拒绝非正/非整数 `timeout_ms`（`#1739`）。
  - 收紧参数与合规校验（不再静默吞参）：`/rooms` 与 `/rooms.bin` 拒绝 `layout=all`（`#1746`）；`render` 拒绝互斥输出模式并在路由前检查 `--theme`（`#1742`）；脚本 `cad.render` 按 `u32` 检查 `max_px` 并拒绝 PDF `max_px` / `format` / `renderer`（`#1744`）；`annotate` 拒绝不符合 `audit --spec` 的新建审查图层名（`#1745`）。
  - 修复块内 `MULTILEADER` 包围盒（`#1708`）、`ATTDEF` 对齐/旋转/OCS 回归测试（`#1709`）、复合线型文字锚点（`#1363`）、`Drawing` 编辑顺序执行（`#1350`）、`split-frames` 失败保留旧输出（`#1460`）。

### 已知问题（将在后续 v14.1.x / v14.2.0 收口）

- **比例与地理坐标**：负值 `DIMLFAC` 三管线分裂（`#1754`）、多页 PDF 第 2 页起跳过比例校准（`#1733`）、`audit` 混用 `DIMLFAC` 显示单位与 CAD 单位（`#1722`）、`render --tiles --gcp` 镜像控制点坍缩与 `--epsg` 冲突（`#1777`）及投影失败回退（`#1773`）、`mcad` 双倍乘比例（`#1771`）。
- **范围与跨管线一致性**：天正实体直扫全库（`#1747`）、重叠块检测漏纸空间与 `*U` 动态块（`#1752`）、`StrokedTextPlan` 误扫块定义内部句柄（`#1755`）、`--split-frames`/`--export-cad-dir --layer` 忽略过滤（`#1757`）、多视口 `--layer` 归零（`#1768`）、纸空间视口独立注释比例与旋转剪变（`#1748`/`#1749`）、`ACAD_TABLE` 与 `MTEXT/TEXT` `ACAD_FIELD` 实时求值不一致（`#1750`/`#1751`）、`cad-shx` 繁/日/韩大字体代码页（`#1758`）。
- **算量/对比/导出/3D**：`--symbols` 跨模板重复计数（`#1767`）、`diff` 对 `LEADER`/`3DFACE` 与块内 `bulge` 量化盲区（`#1734`/`#1735`）、`cad.solveSketch` 矛盾方向误报 `ok: true`（`#1766`）、`cad.exportXlsx` 表名崩溃（`#1756`）、`booleanPolygons`/`cad.place` 大坐标精度问题（`#1761`/`#1763`）、3D Z-buffer 通道 `--ctb` 与反转 `XCLIP`（`#1759`/`#1760`）。
- **写回/反编译/规则演进**：`#1117`（`RoomClosureRules` 缺 5 类几何语义）、`#1312`（`audit`/`query` 追问未接已校准比例）；另有 16 项既有 `ATTDEF`/`TEXT` Aligned/Fit 渲染 `xfail`（`#1709`）。

## [14.0.0] - 2026-12-30

本版汇总 `v13.5.0` 之后的全部 120+ 项合入更新。因 `#1253` 完成四大核心模块 API 统一并移除了 4 个旧顶层 JS 导出，按 SemVer 2.0.0 与 `docs/api_stability.md` 规范升为大版本 **`v14.0.0`**：

- **Breaking（升级前请检查调用方式，目标大版本 v14.0.0）**：统一四大核心模块（`view` / `draw` / `pdf` / `qa`）API 并瘦身 `cad.help()` (`#1253`)：
  - `cad.help()` 改为 ≤2 KiB 的四大模块速查目录，`cad.help('<module|symbol|Class.method>')` 直接从 `compiler.d.ts` 切片；完整声明仍由 `cad.dts()` 返回。
  - CLI 新增显式 `maiyulao-cad import-pdf <in.pdf> -o <out.dwg|dxf>`，`render` 不再重载 PDF→DWG；CLI、JS `cad.importPdf()` 与 Python `import_pdf()` 默认值统一为 `mode='recover'`、`useSourceIdentity=true`。
  - JS `CAD_PUBLIC_EXPORTS` 收敛（40 → 37）：移除 `cad.note` / `doc.note`（改用 `cad.annotate()` / `doc.annotate()`）以及重复工厂 `cad.sketch`（改用 `new cad.Sketch()`）、`cad.ir`（改用 `new cad.ConstructionIR()`）、`cad.path`（改用 `new cad.Path()`）。
  - Python `src/cadpeek/__init__.py` `__all__` 收敛（23 → 19）：统一为 `help`/`dts`/`cad_eval`/`probe`/`inspect`/`query`（`instances=True`）/`render`（按后缀分流）/`measure`（`loops=True`/`rooms=True`）/`audit`/`diff`/`create`/`edit`/`annotate`/`import_pdf`。

### 新增

- **原地编辑已有填充 (`#818`, `#973`)**: 编辑操作 `set` 现在可按句柄修改 HATCH 的图案名(含与 `SOLID`、渐变互换)、`pattern_scale`、`pattern_angle`、`pattern_lines`、`gradient`,并可替换非关联填充的边界。比例和角度为最终值,重复设置结果不变;仅存在于图纸中的自定义图案同样可缩放和旋转。关联填充改图案时保留关联;改边界时按现有规则解除关联并在 `degraded_reasons` 中报告,`strict` 编辑则拒绝。
- **新增坐标、弧长、折弯半径、折弯线性标注与圆心标记 (`#818`, `#979`)**: `dimension` 增加 `mode: "ordinate" | "arc_length" | "jogged_radius"`（后两者分别保存为 `ARC_DIMENSION`、`LARGE_RADIAL_DIMENSION`，需 AC1018 及以上图纸），线性/对齐标注增加 `jog_at`（AutoCAD `ACAD_DSTYLE_DIMJAG_POSITION` 扩展数据）；新增 `center_mark` 条目，按 `DIMCENTER` 生成普通直线（非关联 `CENTERMARK` 对象）。折弯角按 AutoCAD 方式写为 `ACAD`/`DSTYLE` 的 `DIMJOGANG` 覆盖；新图的 `Standard` 与不基于其他样式的新标注样式的 `DIMCEN` 现按文字高度的一半设置（原为固定 0.09；已有图纸中的样式不变）。JS 侧对应 `ordinateDim` / `arcLengthDim` / `joggedRadiusDim` / `centerMark`，批量 JSON、`cad.Drawing` 与编辑事务均可用。
- **新增 `cad.place`、示例/文档与治理机制**: 网格与内缩边界定位 `cad.place` (`#1012`)；发布 `cad_eval` API 稳定性与弃用政策 (`#1234`)；新增 `GOVERNANCE.md` 与分目录 `CODEOWNERS` 一致性门禁 (`#1245`)；精简过期文档并对齐四大核心模块 (`#1244`)；`README` 收录 `TZrender` (`#1261`)。

### 算量、几何一致性与 PDF↔DWG 互转

- **统一规范几何贯穿算量、渲染、PDF 与 DWG (`#978`, `#1264`, `#1266`)**: 净面面积证据与 PDF/DWG 来源三元组（`handle`, `insert_path`, `source_doc`）贯通并增加端到端契约测试。
- **OGC 孔洞提取与柱岛精准扣减 (`#1235`, `#1269`, `#1136`, `#1069`, `#1059`)**: `overlay_ops` 全部改用 `OverlayOptions::ogc()`，切点孔洞不再捏扁外轮廓；房间柱岛扣减改为按实际落入房间内的面积，移除写死的 35% 毛面积硬上限；任意顶点数柱岛按完整边界判重。
- **比例尺与导出保真 (`#1168`, `#1181`, `#1175`, `#1196`, `#1105`, `#1034`, `#1043`, `#1104`, `#1132`, `#1188`, `#1058`, `#1226`, `#1228`)**: 排除 XREF 文本/标注干扰宿主比例尺校准；手动比例不覆盖 `DIMLFAC` 分区；XLSX 面积不可用时不再写 `=SUM` 伪造 0、来源路径按字面文本写入；非有限凸度多段线跳过并透传 `invalid_coordinates`；零扫角 `ARC`/`ELLIPSE` 记为 `degenerate_entities_dropped`；反编译按 OCS 写入平面 `HATCH`、镜像 `-Z` 标注并如实报告无法归位的 `ATTRIB`；回放 `ACAD_TABLE` 逐行高度与精确列宽；显式房间标签规则优先于内置启发式；保留无样条 `HELIX` 与相邻门洞短墙垛。

### 看图、文字、绘图与 diff 修复

- **多段线中的细线段不再漏画 (`#984`, `#1267`)**: `LWPOLYLINE` 与二维 `POLYLINE` 只有部分线段带宽度时，宽度为 0 的线段按对象的凸度、线型、线宽、图层与颜色画成普通线（PNG / SVG / PDF / 布局出图 / Web 页面一致），带宽度的线段仍按填充绘制，忽略非有限 `constant_width`；二维样条拟合控制框顶点按 `SPLFRAME=0` 不再画出。
- **文字/属性/图形 OCS 几何与解码对齐 (`#1208`, `#1100`, `#1201`, `#1224`, `#1205`, `#1176`, `#1086`, `#1186`, `#1052`, `#1195`, `#1078`)**: 显式位于原点的对齐点不再误判为未设置；镜像 OCS 下的 `TEXT`/`ATTRIB` 保持在真实前进侧；按法线投影统一计算文字高度；按宿主语法解码 `ATTRIB`/`ATTDEF`/`FIELD`；`SHAPE` 字形偏移经 OCS 任意轴变换且在缩放 `INSERT` 中只缩放一次；`query.missing_shx_fonts` 与 `inspect` 共用字体注册表（`#1077`）；统一代理标注准入与 `WIPEOUT` 逐实例遮罩。
- **绘图、Web UI 与 diff 稳健性 (`#973`, `#1237`, `#1141`, `#1203`, `#1236`, `#1145`, `#1202`, `#991`, `#1221`, `#1222`, `#1223`, `#976`)**: 只改外观或图案的 `set` 不再被连带解除关联；延迟标注链保留输入下标与绘图顺序；`diff` 沿实际绘制的折线边统计对齐证据并保留重合优先配对（含 `#1145` 拱高容差判直边）；200+ MB DWG 打开与内存峰值优化；Web UI 补齐 stdin 异常监听、批量数组上限与云端地址变更提示；PDF 底图光栅绘制保持在 P2 函数长度上限内。

### CI 与发版门禁

- **主线防饿死、上游对齐与发版 SemVer 守护 (`#1250`, `#1247`, `#1272`, `#1166`)**: `main` push CI 不再被并发取消，补齐 PR 通道 `pytest`/`Web UI` 覆盖，精简 nightly 并将 `upstream-acadrust` 指向真实上游；`sync_versions.py --bump` 强校验 SemVer 递增并修复 `channel_version_watch.py` 严格比较与 `--tag` 解析；新增模块感知 `map_err` 棘轮、`[P2-OVERLAY-OGC-ONLY]`、`[P2-KERNEL-NO-SHADOW-SOLVER]` 及叠单/冻结注册表警告。

## [13.5.0] - 2026-12-29

本版汇总 `v13.4.0` 之后的全部 26 项合入更新（覆盖 Web UI 大图渐进渲染/多语种/AI 页面登录/算量复核、拆图视口与 CAD 目录规划、PDF/HATCH/OLE 位图预览保真、底层依赖瘦身、示例画廊及算量拟合优化）：

### Web UI 性能、交互与 AI 集成

- **大图二进制渐进渲染、Worker 捕捉索引与万级框选加速 (`#962`)**: 新增 `CDRW` (`DrawBinaryV1`) RTC `f32` 二进制画布管线、后台 `snapWorker`/`pickWorker`/`panelBinary` 零拷贝传输、`HighlightsCanvas` 离屏高亮、滚轮缩放 `useZoomStore`/rAF 隔离及多视口 `(space, handle)` 独立分组；保持快速 `inspect` 携带 `texts` 供常用字高推算、`snapPacked` 边缓存保障闭合环识别、`canvasWorker` 旋转文字下划线同步变换与 Worker 异常自动回退 SVG/错误提示、二进制边界校验及 `pickWorker` 场景淘汰 HTTP 兜底。
- **Web 端一键登录 Claude Code (`#964`)**: 侧栏与对话页直接调用 `claude auth login`（支持订阅计划与 Anthropic Console 费用展示），设置原子持久化至 `~/.maiyulao-cad/web.json`（`0o600`），并补齐 6 语种文案。
- **多语种页面与算量复核工作流 (`#945`, `#909`)**: 新增日语、韩语、俄语与法语页面切换；上线清单条目 ↔ 图元证据契约与覆盖层重放引擎（`#867`），取消前端 `MAX_MARKS` 与 `/instances` 截断。
- **一键桌面启动器与打包收敛 (`#900`, `#892`)**: 发行归档附带 Linux/Windows/macOS 桌面快捷启动脚本，一键直开本地 Web 看图器与编辑器。

### CAD 拆图、PDF / OLE 保真与几何算量

- **`--split-frames` 与 `--export-cad-dir` 统一规划及纸空间视口保真 (`#933`, `#930`, `#926`)**: `--split-frames` 优先接管格式校验、双清单写入与单帧独立 CAD/PDF 输出；纸空间拆图按选中视口与出图比例裁图并保持 `Model`/纸空间独立性；稀疏图框与同尺寸排布同行邻框相互印证不再漏检。
- **EMF / WMF 单张位图 OLE 预览恢复与复合填充保真 (`#955`, `#953`)**: 为仅含全幅 `SRCCOPY` 位图的 EMF / EMF+ Dual / WMF 图签 Logo 恢复 `DIB` 预览渲染；PDF 导出与导入保留细窄复合填充路径与填充规则（`#897`、`#925`）。
- **底图缺失尺寸显式报告与多行匹配工具 (`#929`, `#928`)**: 无法记录尺寸的附着底图显式上报而不静默吞没；`cad.eval` 新增 `cad.match` 最小总代价行列匹配。

### 几何核心、架构清理与示例/评测门禁

- **HATCH 孔嵌套与 `segmentRelations` / 曲线求并收敛 (`#912`, `#913`, `#942`, `#950`, `#914`)**: 改进严格内点探测消除共边相邻环误判孔；视口裁切重算局部环；曲线求并超预算提前退出、关闭 trace 下保持孤立样条面身份，并合并 `segmentRelations` 重叠求距、`measure --xlsx` 合计缓存与 `eval` 日志去重修复。
- **底层精简、退休旧入口与架构清理 (`#935`, `#937`, `#943`)**: 将 `vello_cpu` 收敛至 `vello-experimental` 特性并移除 `.glb`/`fontdue` 冗余依赖；移除 SHX 笔画猜测、外部 OCR RPC 与散文等级词典；退休 AutoLISP 解释器与 16 个隐藏旧 CLI 子命令，收紧架构门禁。
- **16 套完整绘图示例画廊与评测/CI 门禁 (`#963`, `#947`, `#924`, `#908`, `#916`)**: 新增 16 个端到端绘图示例脚本及集成回归；补齐共享 Git worktree 指纹、PDF 按导入模式分列评测、WASM 体积预算与 CI 分阶段诊断日志。

### 详细工程修复

- **HATCH 只共边的相邻环不再被误判为孔 (`#911`)**: 环嵌套判定的探测点改用 JTS/GEOS `InteriorPointArea` 扫描线构造，严格落在环的开内部且与起始顶点无关；此前凹环（U 形、L 形等）退回首顶点作探测点，可能正落在相邻环的共边上，导致 `query` 的 `boundary_loops`、`doc.entities()` 的 `loops` 角色与 `parent_index`、`perimeter` 的外环/孔划分及 `exact` 随存储起点变化。对包围盒中线只与零宽“刺”（环沿同一条边去而复返、连接两块实体区域）相交、中线最宽区间为零或仅为浮点噪声的环（如 `canteen.dwg` HATCH `50EC0` 环 6），不再像 JTS 那样退回顶点或放弃探测，而是一次扫描全部相邻顶点纵坐标之间的条带取最宽内部区间，保证有面积的环总有严格内点、仍正确判为孔。共用 `loop_nesting()` 的瓦片 GeoJSON 分面与 PDF 回写外环标志同步修正。
- **`segmentRelations` 共线去重与输入顺序无关、不再填平间隙 (`#873`)**: 去重改为在两段实际重叠区间内按公共角平分线坐标系对称判定，并按规范顺序（长度优先、端点字典序）做贪心代表覆盖；每段只保留未被已保留代表在 `collinear_tol` 内覆盖的部分。修复仅改变绘制顺序时 `unique_len` 由 `1000` 变为 `1010.0000000125`、`0.0009` 间隙被计入实长（`unique_len > main_len`）、以及相距 `0.0036` 的近平行链被并查集传递合并成一条的问题。
- **`segmentRelations` 端头短线按裁剪前原生长度判定，分区计长可加和 (`#880`)**: 此前 `collect_seg_vecs` 用 `bbox` 裁剪后的长度判断 `short_cap`，一条 1000 长的孤立直线在 80 宽窗口内会整段落入 `short_cap_len`、`unique_len` 降为 0，按手册剔除端头后分区漏计。现在端头候选只看线段原生长度，被窗口切短的长线仍计入 `main_*`/`unique_*`，各分区 `unique_len` 之和等于整图；裁剪信息单列 `clipped_count`/`clipped_len`/`clipped_src_len`，被裁成短段的长线单列 `clip_short_*`。端头候选再按裁剪前拓扑细分为 `short_cap_bridged_*`（两端均接同层横向线，真封口）、`short_cap_dangling_*`（仅一端相接）与 `short_cap_isolated_*`（孤立短线）；`against_layer` 参照线同样按原生长度判定，裁剪后的长参照线不再被丢弃。手册改为仅把 `short_cap_bridged_len` 当端头扣除。
- **算量：`segmentRelations` 跨层匹配与双线配对改为在实际重叠区间内逐点求距 (`#875`)**：`against_matched_len` / `paired_face_len` 不再用伙伴线段两端的整体距离均值判定，而是在投影重叠区间内对有符号垂距（随沿线参数线性变化）与 `[min_gap, max_gap]` 双侧距离带求交并按交集长度累计；远超重叠区外延长的参考线不再被误判为 0，仅端点触及阈值的斜线也不再被整段计入，并正确处理部分匹配、反向绘制、穿过零距离与非零最小间距。
- **`measure --xlsx` 与 `cad.exportXlsx` 合计行缓存值不再为 0 (`#876`)**: 自动合计行（`SUM` / `AVERAGE` / `COUNTA` / `MIN` / `MAX`）保留动态公式，同时按已写入明细以 Excel 引用语义（跳过文本/布尔/空白、按行序传播首个错误、`AVERAGE` 无数值为 `#DIV/0!`）计算并写入缓存结果；Summary 跨表合计改为按同一明细求值，保证 Summary、Layers/Blocks 合计与重算结果一致；无法预知结果的公式缓存为空串而非伪造的 `0`（openpyxl `data_only`、calamine 等不重算读取器不再误读为真实零，LibreOffice 会重算此类单元格）。
- **`eval` 日志去重改为按原始记录判等 (`#887`)**: `console.*` 日志先按相邻原始行（含 `[warn]` / `[error]` 级别前缀）完全相等折叠计数，再压缩为预览；超过 240 字符的长行仅中段不同、或换行归一化后相同的不同记录不再被误折叠成 `[xN]`，只有真实重复才累加计数，末级截断也保留 `[xN]` 标记，条数与 2048 字节上限不变。
- **CLI PDF 转 DWG/DXF 严格选页且拒绝无法兑现的选项 (`#898`)**: `render <in>.pdf -o <out>.dwg|.dxf` 改由共享的 `RenderRequest::validate_and_route()` 解析为 `RenderRoute::PdfImport`，不再在公共 `--bbox`/`--norm` 解析与 `cli.exit` 之前提前返回；`--layout` 只接受 `auto`（第 1 页）、`Page N` 或 `N`（`N >= 1`），`Page 0`、`Page X`、`all`、`Model` 等不再静默回退第 1 页，而是在写入前以 `INVALID_ARGS`（退出码 2）拒绝；该路径整页转换、不裁剪，`--bbox`/`--norm`（含非法值）以及 `--layer`/`--grid`/`--format`/`--save-context` 等光栅专属选项一律报错且不落盘；`flow.trajectory` 新增 `pdf_import.select`（请求与解析出的页码）、`pdf_import.region`（整页策略）与 `pdf_import.write`（实际写出页/总页数与格式）三个阶段。
- **PDF 导入按填充规则与子路径方向生成 `HATCH` (`#897`)**：`f`/`B`/`W` 的非零绕数与 `f*`/`B*`/`W*` 的奇偶规则不再在导入时丢失。同向嵌套环（如 `36 36 216 108 re 108 54 72 72 re f`）的内环绕数为 2，现按 ISO 32000-2 §8.5.3.3 实填，`hatch_area` 由 2258.06 mm² 恢复为 2903.22 mm²；奇偶规则、反向内环、相交环、自交单环、镜像与多个不相连环均按规则解析为互不重叠的外环与孔，图案/渐变填充与裁剪路径同样携带规则。
- **注定超出曲线求并点数预算的图更早返回 (`#801`)**：大量圆弧相互重叠时，面积求并最多分 16 批，此前要做完前 15 批才报 `conic_overlay_point_budget`。现在求并前和每批之后先按剩余轮廓的点数推算，确定放不下就立即返回；重叠后保留点很多的图仍可能做满 15 批，耗时基本不变。原因码、空面积和能算出的面积都不变。

### Web UI 算量复核

- **清单条目 ↔ 图元证据契约与覆盖层重放引擎 (`#867`)**: 新增 `web/shared/takeoffLedger.ts`（`takeoff-ledger/v1` / `takeoff-review/v1`）：每行算量强制携带构成图元（`handle + bbox + contrib`），`checkLedger` 校验 `Σcontrib == quantity`、句柄重复计入与非法外包盒；人工增补 / 剔除 / 改归属 / 新建行以不改 DWG 的覆盖层记录，结果一律由基线 + 操作纯函数重放得出（重算即重放、撤销即弹出），重复归属与跨类型改归属被拒绝且不入覆盖层，图纸版本变化后引用已删除句柄的操作标记为待确认而非静默丢弃，未标定比例时拒绝凭空生成面积/长度；`rowsOf` 支持图元反查归属行。
- **高亮不再静默截断 (`#867`)**: 移除 `Highlights.tsx` 的 `MAX_MARKS = 1500` 硬顶，改为按样式合并为单一路径全部绘制；Node 与内嵌 Rust Web 后端的 `/instances` 取消 2000 条上限；算量面板在块行高亮数少于计数时明确提示人工核对。

## [13.4.0] - 2026-12-28

本版汇总 `v13.3.0` 之后的全部 47 项合入更新（含内嵌纯 Rust Web UI 演进、原生 Excel 算量与 QTO 桥接、RTree/HLOD 渲染加速、编译器/反编译器属性保真与多画图保存重构）：

### Web UI 插件与 AI 算量 / Excel 原生导出

- **内置纯 Rust Web 插件演进与多媒体提问 (`#798`, `#859`, `#839`)**: 集成纯 Rust `cad-web` Web UI 插件与 `maiyulao-cad web` 子命令；Web AI 对话新增图片、PDF 与文本文件附件提问能力；中英文 README 上线团团 AI 赞助接入说明。
- **原生 Excel 公式工作簿导出与 QTO 算量桥接 (`#871`, `#865`, `#863`)**: `cad_eval` 与 `measure` CLI 新增基于 `rust_xlsxwriter` 的原生带公式 `.xlsx` 工作簿导出；新增纯几何 QTO 桥接辅助函数与 AI 算量实战指南；`query` / `cad_eval` 为 `HATCH` 提供分环边界、各环独立周长与顶点省略说明（`loops` / `vertices_omitted`）。

### 渲染性能、SHX 字体与 PDF/DXF 恢复保真

- **空间索引渲染提速与渐变/多段线/堆叠分数修复 (`#841`, `#833`, `#843`, `#840`, `#860`, `#872`)**: 消除二次构图并引入空间 RTree/HLOD/LOD/实例化与 vello 分批波次渲染；`cad-shx` 改用 `OnceLock` 懒加载并共享基础注册表覆盖层；修正反转/导入径向渐变方向、经典 2D 多段线分段线宽绘制及 MTEXT 堆叠分数横线/斜线；**填充不再触发缺少 SHX 字体的误报 (`#811`, `#872`)**：`HATCH` 不使用字体，`inspect` 与 `render`（PNG/PDF/SVG）不再因图中有填充就把未使用的文字样式计入 `missing_shx_fonts` 降级，文字/`SHAPE`/复杂线型仍照常告警，`query` 仍完整列出引用缺失字体。
- **DXF 无表头符号表恢复与 PDF/表格保真 (`#857`, `#856`, `#858`, `#800`, `#794`, `#793`, `#789`, `#842`)**: 将 `acadrust` 升至 `d38da920`，`BLOCK_RECORD` 等符号表缺少 `0 TABLE` 表头时仍按表记录读入（修复 `recover02.dxf` 报 `EMPTY_DRAWING`），四维门禁报告保留全部硬失败明细（`fail_samples`）且夜间全量矩阵超时放宽至 45 分钟；PDF 导出与转换恢复 `Standard` SHX + BigFont 字体并保留文本透明度，填充 `ACAD_TABLE` `*T*` 匿名块；支持无块定义标注格式化文本、`query` 跨布局隐藏图层过滤、忽略遮罩后方单位注释及块属性纳入包围盒统计。

### 绘图编译器、事务与反编译保真

- **同一 `Drawing` 可重复保存、路径预检与 `toSpec()` 精确诊断 (`#807`, `#812`, `#813`, `#795`, `#862`, `#870`)**: 每次 `save()` 都写出完整图纸，可先后存 DXF 与 DWG，也可继续绘制后再存；路径/版本有误或缺少定义时修正后可对同一对象重试；超过 8 张或累计 50 万对象按最近未使用安全释放未修改已保存图纸（拒绝对象不计预算）；`checkSavePath` 先校验扩展名/重名/边界再建原生会话，避免路径错误误释其他已保存图；`toSpec()` 精确区分 `COACH_SPEC_SAVED` 与 `COACH_SPEC_STREAMED`；`block()` 统一校验并避免嵌套子块重复写入。
- **LWPOLYLINE/TEXT/MTEXT/线型比例双向读写与关联填充重算 (`#830`, `#831`, `#854`, `#855`, `#861`, `#796`, `#815`, `#838`, `#824`, `#822`, `#787`, `#788`, `#790`, `#791`, `#792`, `#823`, `#825`, `#832`, `#844`, `#845`, `#846`)**: 支持实体线型比例、LWPOLYLINE 全局/分段线宽、TEXT 宽度因子/倾斜角/镜像、MTEXT 附着点与行距写回与反编译，新增 `EditTransaction.textStyle`；关联填充部分边界重算扩展至缩放、旋转、拉伸与混合变换；平面块阵列全格重放、插入/标注/填充/遮罩/表格线宽线型保留、空白表元、动态块可见性与 `-Z` 镜像支持、样条拟合末端切向与 B-spline 填充求值、`CoachError` 诊断与 Worker 往返校验，以及 AC1021 透明度保护与 R12/R14 DXF 兼容保存。

### SDK、架构清理与门禁收敛

- **npm 7 动词迁移、兼容保留与死代码清理 (`#827`, `#828`, `#826`)**: 将 npm SDK 与 `verify_standalone.py` 迁移至 7 个核心 CLI 动词并保持 `search()` 与非 `.pdf` `exportPdf()` 向后兼容；清理已核验无用的 Rust shim 与 PyO3 绑定并收紧 `P2` 架构门禁基线。

## [13.3.0] - 2026-12-28

> 🎉 **1,000+ GitHub Stars 里程碑致谢**：`maiyulao-cad` 已正式突破 1,000 GitHub Stars！衷心感谢每一位贡献代码、提交 Issue 与测试样图的开发者及工程伙伴：[@yx-elite](https://github.com/yx-elite)、[@wcnzd](https://github.com/wcnzd)、[@suwubee](https://github.com/suwubee)、[@tqsJohn](https://github.com/tqsJohn)、[@shanliuling](https://github.com/shanliuling)、[@Kaleidoscope-XinFang](https://github.com/Kaleidoscope-XinFang)、[@asldja101](https://github.com/asldja101)、[@AXBIAO](https://github.com/AXBIAO)、[@dhb520cat](https://github.com/dhb520cat)、[@xieqing0918](https://github.com/xieqing0918)、[@liujiaqi222](https://github.com/liujiaqi222)、[@Levier007](https://github.com/Levier007)、[@mj8724](https://github.com/mj8724)、[@pipiguai87-alt](https://github.com/pipiguai87-alt)、[@kanalia7355](https://github.com/kanalia7355)，以及上游 [acadrust](https://github.com/hakanaktt/acadrust) / [Open CAD Studio](https://github.com/HakanSeven12/OpenCADStudio) 与 [LINUX DO](https://linux.do) / QQ 交流群社区！

本版汇总 `v13.2.0` 之后的 16 项合入更新（`#760`, `#761`, `#763`, `#765`–`#775`, `#784`, `#786`）：默认工作集内存预算提升至 **`3 GiB`**（配套单图默认打开预算提升至 `256 MiB`）、新增面向 Autodesk 标准的 `audit --spec` 规范合规校验与写回预检、统一 MTEXT 排版断行与包围盒规则、修正未置位标注文字点与 `XCLIP` 裁剪边界对 `bbox`/`summary` 的拉伸、修复真彩色/透明度反编译与编辑事务保真、新增 `cad_eval` 场景游标分页筛选，并强化严格选项与阵列输入校验。

### 运行时内存上限与规范合规校验

- **默认工作集内存预算提升至 `3 GiB` (`#786`)**: 将默认 `DEFAULT_WORKING_SET_MB` 由 `2048 MiB` 提升至 `3072 MiB`（`3 GiB`，Linux 下仍结合 `RLIMIT_AS`、cgroup 限额与 `MemAvailable` 自动收紧并保留 `MAIYULAO_WORKING_SET_MB` / `CADPEEK_WORKING_SET_MB` 覆盖），同步将 JS `cad.open` / `eval --max-open-bytes` 默认字节配额提升至匹配的 `256 MiB`（`3 GiB / 12`），使 `188–234 MiB` 超大真实工程 DWG 免参数直接打开，同时继续拦截超出 `3 GiB` 预算的畸形输入。

- **Autodesk DXF/DWG 规范合规审计 (`#760`)**: 新增 `maiyulao-cad audit --spec` 与写回预检规则，校验实体/版本兼容性、传统编码代码页及透明度规范；同步接入 CI 规范门禁 `scripts/eval/dxf_spec_gate.py`，并在既有图纸含历史告警时不误阻断无新增违规的编辑写回。
- **AEC 代理兜底、统一缺字判定、`linetype_counts` 与来源定位 (`#761`)**: 为带类横幅框（如 `AecDbWall`）的代理图形正确标记 `needs_oda_fallback=true`；对齐 `inspect` 与 `render` 的 `missing_shx_fonts` 判定（覆盖标注样式、复杂线型及无扩展名字体）；`inspect` 新增 `linetype_counts`（并在 `--budget-tokens` 裁剪时优先让位给核心检索字段）；`draw.saved` Trace 事件补充来源索引与脚本行号；明确 README 焊缝图示例用法。
- **编辑保真降级明确告警 (`#772`)**: 发布保真降级编辑时明确输出写入降级告警。

### 几何边界、MTEXT 排版与编译器分页/校验

- **未置位标注文字与 `XCLIP` 边界不再拉歪 `bbox` (`#763`)**: 组码 11 为零的未手工定位标注改为沿标注线/弧中点计算（覆盖带 Z 标高情形）；`summary()` 可见外框按有效 `XCLIP` 边界裁剪并在未相交单元复用块缓存外框以保持性能。
- **MTEXT 统一换行与包围盒 (`#775`)**: 将 MTEXT 断行排版逻辑下沉至 `cad-scene-ir`，使渲染与 `inspect`/查询包围盒共享一致宽度估算、混合字高、多栏/段距对齐规则，超框长词保持完整不强拆，`\~` 不再断行。
- **场景游标分页与文本空间过滤 (`#771`)**: 为 `doc.entities()`、`doc.rawEntities()` 与 `doc.texts()` 统一引入 `DocPageOptions`（`offset`、`limit`），`doc.texts()` 补充 `bbox` 与 `include_occluded` 过滤并与 `query` 保持一致的 `(y desc, x asc, handle)` 锚点排序。
- **严格选项、阵列参数与法兰示例修复 (`#765`, `#766`, `#767`, `#768`, `#773`, `#774`, `#784`)**: 修复 `polarPattern` 改参数后 12 孔圆心偏移问题及四维评审套题期待值（`#765`, `#784`）；`stretch` 支持通过批量 `ref` 解析目标（`#766`）；`annotate --edit` 与 JS `commit`/`open` 严格拒绝未知或拼写错误的 `strict`/`dry_run` 选项（`#767`, `#768`）；`linearArray`/`polarArray`/`polarPattern` 在绘图前校验数量与非负半径（`#773`）；更新示例与文档指引至 `cad_eval`（`#774`）。

### 真彩色与透明度保真

- **图层与实体真彩色 / 透明度往返保真 (`#769`, `#770`, `#784`)**: `decompile` 与 `beginEdit()` 事务完整保留 `{ rgb }` 真彩色、`ByBlock` 颜色与实体/图层透明度（`0..=90` 整数百分比），修复不可精确往返透明度值导致的重放失真。

## [13.2.0] - 2026-12-27

本版汇总 `v13.1.0` 之后的全部 25 项合入更新（23 个功能/修复 PR + 2 项 Web UI 增强）：完成 `acadrust` 上游同步与全量 Rust 依赖升级、打通 `stretch`/`explode`/`offset` 尖角/多段线倒角/独立闭合环关联填充重算/块边界只读修剪延伸、`DIMLUNIT` 标注格式与 MTEXT 统一排版、严格遵守 DXF `453=2` 双色渐变与真彩色/透明度、径向与 SVG 渐变保真导出、JS 严格参数校验与双重载提示、反编译样式与线宽线型保真、以及 Trace 配额与审图/面积说明增强。

### 底层依赖与 `acadrust` 同步

- **`acadrust` 同步上游与全量依赖升级 (`#731`, `#732`, `#738`)**: 将 `acadrust` 同步至上游 `78b031be`（保留 3 项保真补丁），并进一步升至 `e5a1b7c8` 支持 `DIMLUNIT`/`DIMFRAC`/`DIMZIN` 标注格式；升级工作区全部 Rust 依赖至最新版本并移除过渡包 `geo-compat-033`（继续通过 Release `<= 50 MiB` 体积门禁、`cargo-machete`/`cargo-shear`/`cargo-audit` 校验）。

### 关联编辑、绘图操作与对象修改

- **通用拉伸 `stretch` 与一级炸开 `explode` (`#746`, `#747`)**: 新增 `stretch`（支持 `LINE`、`LWPOLYLINE`、`ARC` 局部顶点拉伸及整圆等整体移动，#495）；新增 `explode`（支持 `INSERT` 与 `LWPOLYLINE` 单层炸开并维持句柄与属性映射，#496）。
- **多段线圆角/倒角、尖角偏移与块边界只读修剪延伸 (`#735`, `#736`, `#745`)**: `fillet`/`chamfer` 支持 `LWPOLYLINE` 顶点处理（`all`）及跨图层 `layer` 选项（#488）；`offset` 新增 `corners: "sharp" | "round"` 尖角模式并保留源圆弧（#489）；`trim`/`extend` 支持将 `INSERT` 与嵌套图块作为只读剪切/延伸边界（#490）。
- **关联填充闭合环重算、全量阻断汇报与句柄解析修复 (`#737`, `#744`, `#749`)**: 移动独立闭合环关联填充的部分边界时重建环并保留图案、比例与关联性（#542）；`annotate --edit` 拒写时一次性汇报全部被保护/阻断对象（#441）；修复既有图纸上 `trim`/`extend`/`offset` 通过 `ref` 解析十六进制句柄（#742）。
- **标注样式继承与 `DIMLUNIT` 格式化 (`#730`, `#738`)**: `dimension_styles` 支持 `based_on` 继承已有样式及可选 `scale`（#704）；标注文字按 `DIMLUNIT`/`DIMFRAC`/`DIMZIN` 格式化（#703）。

### 渐变、真彩色、透明度与渲染导出

- **强制双色渐变（DXF `453=2`）与真彩色/透明度 (`#752`)**: 对齐 Autodesk `HATCH` 规范，创建渐变强制 `453 = 2`（防止商业 CAD 丢弃 3/4 色渐变填充），读取遗留 `453 > 2` 图纸时发出 `hatch_gradient_exceeds_2_colors(N)` 告警；新增实体与图层级 TrueColor `{ rgb: [r, g, b] }`（组码 `420`）与 `transparency`（组码 `440` / `AcCmTransparency`）及可执行 `Fix:` 错误提示。
- **径向/多色标渐变渲染与 SVG 渐变导出 (`#753`)**: 补齐 `tiny-skia` / `vello` / `krilla` PDF / SVG 的径向与线性渐变及 `stop-opacity` 导出，修正 `SPHERICAL`/`HEMISPHERICAL` 渐变方向与 `CYLINDER` 偏移以对齐 BricsCAD V27 与 Autodesk 规范。
- **MTEXT 排版统一与原始格式保留 (`#729`, `#734`)**: 统一渲染与包围盒的 `5/3` 行距、空行高度及按单词/CJK 断行规则（#698, #695）；新增 `set.raw_value` 与 `query --include-raw-text` 无损保留 MTEXT 格式代码（#493）。

### 编译器契约、反编译、审图与可观测性

- **JS 选项严格校验、`ellipse` 双重载与 SHX 兜底提示 (`#748`, `#758`)**: 严格拒绝未知选项键并返回可执行 `how_to_fix`，支持 `ByLayer`/`ByBlock` 颜色及类型化线宽，补齐 `dimStyle.based_on`/`rgb`/`transparency`；将 `ellipse` 拆为数值半径 `(rx, ry)` 与向量+比例 `(majorAxis, ratio)` 两个 TS 重载并校验 `0 < ratio <= 1`；清晰说明 `missing_shx_fonts` 系统 CJK 字体回退机制（`--shx-dir` / `CADPEEK_SHX_DIR`）；补充 `save()` 拒覆盖抛错、`decimals: 3` 默认值与 `audit` 字段说明并清理 `docs/distribution_channels_status.md` 过期版本提示。
- **反编译文字样式、镜像椭圆弧与线宽线型保真 (`#733`, `#756`, `#757`)**: 反编译保留 SHX 文字样式并在实体前注册（#709）；修正 `-Z` 法向镜像椭圆弧起止角方向（#754）；保留椭圆、样条与引线的实体级线宽与线型（#755）。
- **审图面积范围、零面积填充告警与 Trace 配额 (`#750`, `#751`)**: `audit area_checks` 跳过明细表单元格、`measure` 输出 `area_scope` 说明、对零/无效填充面积给出 `hatch_area_zero_or_invalid(N)` 告警，并明确 `render --help` 中 `recover` 与 `visual` 区别；`trace.entity` 按阶段限制最多 `256` 条并新增 `draw.summary` / `render.summary`。

### 本地 Web UI

- **大图加载加速与 AI 问答确认 (`#726`, `#727`)**: 优化大型图纸首开速度；支持 AI 在侧栏向用户发起澄清提问，并在每次联网搜索前征求确认。

## [13.1.0] - 2026-12-27

本版汇总五大调用渠道对齐、内核算法升级、垂直行业包插件解耦、PDF 曲线直出与本地 Web UI 四项增强。

### 渠道对齐与关联编辑默认值

- **五大调用渠道对齐与非严格编辑默认值 (`#718`)**: Python `cadpeek` 新增 `eval()` 与 `compiler_dts()` 直通 `cad_eval` 内核；`npm/index.js`、`SKILL.md`、`.claude-plugin/` 与 CLI 帮助文对齐 `v13` 调用面，移除幽灵 `schema` 提示；`EditExtendedReq` 默认启用 `allow_lossy: true` 以降低复杂真实图纸的安全拒写概率（Web UI 在 `#720` 中显式传 `allow_lossy: false` 保持严格写回）。`mcp-registry.yml` 增加 `server.json` 版本与 MCPB URL 一致性校验门禁，防止预发期间误推送。

### 内核算法升级与插件解耦

- **SOTA 内核几何与求解升级 (`#722`)**: 新增 `spline_reconnect.rs` 样条重接、`dyn_block_eval.rs` 动态块求值，并强化 `sketch_solver.rs` / `sketch_dm.rs`、`planar_cycles.rs`、`offset.rs`、`biarc.rs`、`boundary.rs` 与 `relink/adjust.rs` 精度与鲁棒性（含切线射线角点修正）。
- **垂直行业语义包插件化 (`#723`)**: 将建筑（AEC）、天正（TArch）与机械（MCAD）垂直语义分析包迁入 `rust/plugins/domains/`，引入 `domain-packs` / `cli-core` Feature 边界与 `plugin_host` 适配层，保持核心内核领域无关。

### PDF 导出与性能

- **样条直出曲线 (`#716`)**: PDF 导出将样条直接写入自身曲线段，避免逐采样点拆成大量独立曲线，显著减小输出体积并提升矢量质量。

### 本地 Web UI

- **新建空白图纸 (`#719`)**: 支持从空白画纸直接启动新图纸（公制/英制），补充未见对象提示与空图层处理。
- **Web 端保持严格写回 (`#720`)**: 在 CLI 默认切换为非严格编辑后，Web UI 显式发送 `allow_lossy: false` 并兼容 `<= 13.0.0` 旧版参数错误。
- **AI 问答侧栏 (`#721`)**: 内置本地 Claude Code 问答入口，支持针对当前打开图纸提问并按需引用选区、图层与图块。
- **填充置后与 DRAWORDER (`#724`)**: 新建填充默认置于线条后方，并开放 `DRAWORDER` 绘图次序命令。

## [13.0.0] - 2026-12-26

### 升级前请检查调用方式

旧版 `schema`、`cad.schema()` 和 `mcp --profile` 已移除。启动命令改为 `maiyulao-cad mcp`，由 `cad_eval` 调用内置的 `cad` 接口。运行 `maiyulao-cad eval --dts` 查看类型与参数。请先迁移旧脚本再升级。

- 画图、查询和回放可以关联来源记录、嵌套实例以及部分拆分、合并和保存操作。交付前仍需复开检查关联和未授权改动。
- PNG 和 PDF 共用更多图像放置与几何计算。矢量 PDF 支持曲线、重复图形和可搜索 SHX 文字。带有可信来源与放置记录的 PDF 可按可见成员重建组块。缺少层级记录时，推断组块不代表原图结构。
- 在 `cad.measure` 和文档的 `measure` 中传入 `{rooms:true}` 可取得房间候选、虚拟边、来源及降级原因。使用前应核对比例、边界和明细表。
- 增加 Web 本地助手服务和阵列输入修正。改进镜像对象、线型和文字的转换。改图评测分别检查图纸产物和回答，并统计重复成功率。
- 已知限制包括倾斜图块的编辑范围、文字边界与实际字形偏差、部分 DXF 写回的非目标记录差异。后续验收见[交付计划](https://github.com/daugf2527/maiyulao-cad/blob/main/docs/roadmap.md)。

- **Breaking — Retire JSON Schema & Legacy MCP Profiles**: Removed `cad-plugin-api::command_spec` (2,701 lines), `cli_schema.rs`, the `maiyulao-cad schema` CLI subcommand, `cad.schema()`, the hidden `mcp --profile` flag (`core`/`full`/`aec`/`mcad`/`extended`), all legacy JSON MCP tool handlers, and legacy MCP resource templates. `maiyulao-cad mcp` now exposes only `cad_eval` and workflow prompts; `cad-plugin-api` keeps `reason_codes`, `rule_pack`, `analyzer`, `elicitation`, and `enabler`. `agent_task_eval.py` retires `--arm mcp_core` for live runs (use `compiler` or `code_js`).

- **Edit Leaders (`#620`)**: `annotate --edit` and `cad.edit` accept `delete`, `move`, `copy` and `set` for LEADER and MULTILEADER in Model and on a sheet. A move takes every stored point along, and the saved file is checked for that. `set` changes the layer, color, linetype and lineweight, and `value` the text of a MULTILEADER. Deleting a LEADER also takes its link off its text. A LEADER with a linked text cannot move or be copied. Annotative MULTILEADERs, new geometry or text for those with block content, and text that would no longer meet its leader lines are refused. That includes text with a centered corner, as `add` stored it in 12.5.0 and before.
- **Text of a new MULTILEADER beside its leader lines (`#672`)**: `add` stored a centered text corner, so AutoCAD drew the leader line through the text. It now stores the left corner, or the right corner with the text to the left of `at`, when every tip is clearly to the right of `at`. The picture and the bounds of a MULTILEADER now follow its stored corner, and in a block its text turns with the block, as MTEXT does. `audit` no longer uses the text of a MULTILEADER as the label of another leader.
- **Join LINEs into One LINE (`#610`)**: `join` in `annotate --edit` and `cad.edit` accepts `"result": "line"`. LINEs that lie end to end on one straight line become the first LINE, which keeps its handle, and the others are removed. Without `result` a join still gives an LWPOLYLINE.
- **Typed Carets in MTEXT (`#696`)**: `^J`, `^I` and `^M` stored in the text of an MTEXT were read as a line break, a tab and nothing. They are plain text now in `query`, `inspect` and the picture, as in AutoCAD. A line break or tab that a DXF file writes as `^J` or `^I` still counts.
- **Space before a Formatting Code in SVG (`#699`)**: An SVG viewer dropped the space of an MTEXT before or after a formatting code and stretched the word beside it. The space stays now.

## [12.5.0] - 2026-12-26

本版整合关联编辑与 DWG/DXF 写回校验，支持移动共用边界、更新关联尺寸、拉伸矩形单边和编辑布局对象。复杂边界仍可能无法安全重接，交付前请在目标 CAD 中复开并核对填充和尺寸。

### Associative editing and writeback

- **Shared boundaries and dimensions (#640)**. Moving supported boundary segments can update adjacent hatch loops and attached dimensions together. Edits check source snapshots, dependent geometry and the reopened drawing before publishing the result. Some finite supports and mixed curves still prevent safe reconnection. Check hatches and dimensions after regeneration in the target CAD application.
- **Stretch one rectangle edge (#538)**. The new `stretch_rect_edge` operation moves two vertices of a closed, axis-aligned, straight-sided four-vertex LWPOLYLINE and keeps the opposite side fixed. The opening relocation example shows how to include related objects in one transaction.
- **DWG and DXF fidelity (#598, #601, #640, #641)**. Check text encoding and dictionary entries on writeback, resolve text styles for default table styles and account for defaults the destination format cannot store. Built-in hatch patterns follow the drawing’s `$MEASUREMENT` setting independently of insertion units.

### Export, Web UI and project audits

- **Export and decompilation (#617, #618, #630, #639)**. PDF page coordinates use three decimal places. Decompiled code preserves gradient colors, lineweights and layer plot settings, and converts MTEXT formatting to plain text.
- **Local Web UI (#625, #626, #642)**. Keep drawings loading with many tabs open and prevent unknown command names from launching unrelated commands. The CLI smoke test checks hatch spacing with the sample’s imperial pattern library.
- **Project audits (#563)**. Project audit failures use typed errors. A per-file CI check prevents growth in string-based errors.

### Layouts, drawing operations and measurement

- **Decompiled Hatch Patterns (`#545`)**: `decompile()` writes the lines of a custom hatch pattern without the scale and angle, which it writes separately. Running the code applied both twice.
- **Edit Objects on a Sheet (`#494`)**: `annotate --edit` changes, moves, copies, trims and deletes objects on a layout sheet, not only in Model. `add` takes `layout` with the name of an existing sheet; Model stays the default. One operation cannot use objects of two layouts, and viewports stay protected. `expected_changes`, assertions and `impact` cover the sheets (`scope` is then `layout_entities` / `top_level_layouts`). `query --dependencies` accepts objects on a sheet.
- **Layer and Color of Linked Objects and Dimensions (`#486`)**: `set` with only `layer`, `color`, `linetype` or `lineweight` in `annotate --edit` and `cad_eval` now accepts objects linked by a constraint, an associative hatch, a group or an attached dimension, every kind of DIMENSION, and every block reference. It was refused as if the object moved. The graphics of a dimension change layer with it (refused when two dimensions share them), and a hatch keeps its new color when its outline moves in the same edit. A `set` that also changes geometry or text keeps all checks.
- **Draw Order in Edits (`#509`)**: `annotate --edit`, `--create` and `cad.edit` accept `draw_order` to send Model objects to the back or front, or just behind other objects. A solid hatch no longer has to cover the text inside it.
- **REGION Area (#280)**: Planar REGION entities whose boundary closes now report their net area (holes subtracted, projected onto XY) as one closed row per face in `query`, and the same area enters `measure` and `audit` totals. A ring shared by two adjacent faces is listed by `--loops` but not subtracted from their union. When a REGION covers part of a hole of another one, the totals are withheld with `unresolved_curve_containment`. `measure --source` and `render --source` accept these rows.
- **REGION Area Certainty (#280)**: When the area of a REGION in the measured selection cannot be computed, `measure` and `audit` now withhold net and gross totals, report `area_certainty` `partial` or `unavailable` and name `acis_region_geometry_omitted(N)` instead of returning a total marked `exact`.
- **REGION Placement (#280)**: Inside a drawing, REGION outlines no longer have their ACIS body placement applied twice, so `query`, `inspect`, `render` and block extents report them where they are drawn.

## [12.4.0] - 2026-12-25

**天正 `AC1027` / `0x0c13` 全系解码与坐标校验、本地 Web UI 扩展至标注/填充/椭圆/引线/拖拽修剪、PDF/SVG/瓦片/渲染导出增强、`query`/`diff`/编译器/`decompile`/编辑保真修复、拓扑与性能加固、Release 体积门禁升至 `50 MiB` · Tianzheng `AC1027`/`0x0c13` Decoding & Coordinate Validation, Local Web UI Drafting Tools, PDF/SVG/Tile Export Fixes, `query`/`diff`/Compiler/`decompile`/Edit Fidelity Fixes, Topology & Performance Hardening, `50 MiB` Release Size Gate**

### Local Web UI (`#543`)
- **Drafting & Trimming Tools (`#543`)**: Added dimensions (`DIM`/`DLI`/`DAL`/`DRA`/`DDI`/`DAN`), solid/pattern hatch, ellipse, leader, justify for new text, property overrides for new objects, block attribute text editing, and drag/fence trimming and extending (source-run `web/`, `"private": true`). Removed the temporary `Math.sqrt(scale)` hatch-scale workaround after `#546` landed.

### Tianzheng (`AC1015` / `AC1018` / `AC1021` / `AC1027` / `T20 0x0c13`) Decoding (`#570`, `#574`, `#575`, `#577`, `#579`–`#582`, `#584`–`#586`, `#588`–`#589`, `#591`–`#592`, `#597`, `#599`, `#602`–`#606`, `#608`)
- **Modern `T20 0x0c13` & `TDBXDATAMAP`**: Added 34-key `0x0c13` cipher table and `B57091A6` cipher decoding (`#584`, `#588`), decoded 6 `TDBXDATAMAP` classes (`#589`), normalized `^L`/`^C` caret codes and 5 exact `0x0c13` classes (`#591`), full `TCH_SHEET` table grids/merges/cells (`#599`), `TCH_DIMENSION2` runs/scales/offsets/segments (`#604`), `TCH_MULTILEADER` landing bar and dual-line labels (`#605`), `TCH_HVACDIMENSION` S1 label/height/rotation (`#606`), and `TCH_RECT`/`TCH_ARROW`/`TCH_AXIS_LABEL` (`#608`). Prioritized `0x0c13` decoders with `0x304e0413` elevation and unified `TCH_SHEET` style mask (`#603`), enforced exact `0xaaa` tail before `TCH_MULTILEADER` RD2 form (`#597`), and rejected keyed `0x0c13` ciphertext and 3D element heights on opening labels (`#602`).
- **`AC1027` & Legacy `AC1015`/`AC1018`/`AC1021`**: Completed `AC1027` decoders across `tag06` MEP/multileader/equipment/rectstair (`#575`), wall variants `0x25`–`0x27`/split openings/`tag07` rupture (`#579`), split-string geometry for 7 annot/text classes (`#580`), `TCH_DIMENSION2` chains across tags `0x05`–`0x07` (`#581`), `TCH_HVACDIMENSION` (`#582`), `TCH_RECT` (`#585`), `TCH_FLOORPIPE` (`#586`), and `AC1021` `TCH_PIPE` DN label (`#592`). Completed legacy `AC1015`/`AC1018`/`AC1021` decoders and end-to-end outline wiring (`#577`), T20 coordinate validation and decoupled enabler ablation (`#570`), and full per-class decode counts without false ODA fallback (`#574`).

### Query, Diff, Measure & Render (`#519`, `#534`, `#535`, `#537`, `#571`–`#573`, `#583`, `#593`, `#600`, `#609`, `#611`)
- **Own Properties & RGB/ACI (`#519`, `#583`)**: `query --include-properties` reports entity/INSERT `own` color/linetype/lineweight plus `drawing_properties` (`#452` / `#519`); RGB colors and their nearest ACI are now reported (`#491` / `#583`).
- **`diff` & `measure`/`audit` (`#535`, `#537`, `#593`)**: `diff` now reports linetype/lineweight changes (`#593`) and small turns/scale changes on block references (`#537`); `measure`/`audit` exclude text occluded by `WIPEOUT` from loop labels (`#535`).
- **PDF, SVG, Tiles & Text Layout (`#534`, `#571`–`#573`, `#600`, `#609`, `#611`)**: `render --layout all` to PDF skips empty sheets and reports them in `skipped_layouts` (`#611`). Multi-column and linked `MTEXT` now use column width (`#600`), and `CustomTextSpan` wraps via `rich_ir` font metrics (`#609`). Forwarded `--shx-dir` to PDF/SVG, embedded SVG rasters, and aliased PDF Page 1 (`#573`); honored `--format pdf` on split-frame export and enforced `cad_eval` `timeout_ms` (`#572`); conserved tile `cad_bbox`, calibrated DXF read factor, and preferred `PATH` over stale `localDev` in npm (`#571`); emitted separate GeoJSON polygons for disjoint hatch regions (`#534`).

### Compiler, `decompile()`, Edit & Annotate (`#531`–`#533`, `#546`, `#551`, `#555`–`#558`, `#590`, `#619`)
- **Hatch & Decompile Fidelity (`#546`, `#551`, `#556`, `#558`, `#590`, `#619`)**: Fixed double-applied hatch pattern scale/angle (`#541` / `#546`), drew hatches with separate areas again (`#549` / `#590`), preserved non-zero `base_point` of referenced blocks (`#614` / `#619`), reported unsupported members inside referenced blocks (`#551`), applied render options passed by scripts (`#556`), and rendered `ConstructionIR` with parameters modified via `ir.param` (`#558`).
- **Validation & Safety Guards (`#531`–`#533`, `#555`, `#557`)**: Refused edits when the drawing changed after `cad.open` (`#531`), refused non-drawing output paths in `annotate` (`#532`), judged overridden dimensions by displayed value (`#533`), refused overlay notes for paper layouts (`#555`), and refused `ssget` modes requiring an interactive editor (`#557`).

### Performance, Architecture & CI (`#536`, `#560`, `#561`, `#567`, `#568`, `#594`, `#595`, `#624`)
- **Topology & Performance (`#560`, `#561`, `#568`, `#594`, `#595`)**: Eliminated endpoint clustering/noding stalls on dense drawings (`#568`), switched local-frame difference overlay to `i32` engine to prevent `i64` snap hangs (`#595`), made `scene_ir` text-center index lazy (`#267` / `#561`), returned early from `cross_check_schedule` when empty (`#594`), and stabilized viewport build timing tests (`#560`).
- **Lexers, Installer & CI Gate (`#536`, `#567`, `#624`)**: Replaced MCAD annotation regexes with lexers (`#279` / `#567`), added absolute folder to `PATH` on Windows installer (`#536`), and raised the release binary-size gate from `36.0 MiB` to `50.0 MiB` (`#624`).

### Docs
- Replaced README logo with the official Web UI logo (`47801841`, `df75ad43`).

## [12.3.0] - 2026-12-24

**老版天正（`AC1015`/`AC1018`/`AC1021`）全链路接通与渲染/表格/坐标/房间校准、新增源码运行本地 Web UI、编辑功能增强（标注样式/线型/关联填充/`ByLayer`/`ByBlock`/镜像阵列文字与 XDATA）、计量与渲染参数校验对齐、3D/字体/XREF 性能与稳定性加固 · Legacy Tianzheng (`AC1015`/`AC1018`/`AC1021`) End-to-End Pipeline & Renderables, Source-Run Local Web UI, Drawing Edit Enhancements (DimStyles/Linetypes/Associative Hatch/`ByLayer`/`ByBlock`/Text Mirror-Array/XDATA), Measure & Render Validation Parity, 3D/Font/XREF Perf & Stability Hardening**

### Local Web UI (`#457`)

- **Local Loopback Web UI (`web/`, source-run)**: Added a local browser-based drawing viewer and editor (`npm run dev` under `web/`, React/Vite/Hono). Binds strictly to `127.0.0.1` with loopback IP, `Host` allowlist, `Origin`, `Sec-Fetch-Site: same-origin`, and `X-Maiyulao-Client: web` guards, streaming upload/JSON limits, quota-tracked temp files, shell-free `execFile`, and strict XML/SVG allowlist sanitization. *Note*: `web/` is `"private": true` (`0.0.0`) and runs from source; it is not bundled into the standalone CLI/PyPI/npm release artifacts.

### Legacy Tianzheng (`AC1015` / `AC1018` / `AC1021`) Decoding & Renderables (`#477`, `#515`, `#524`)

- **Legacy O(1) Decoders & Dual-Track `PROXYGRAPHICS` Contract (`#477`, `#515`)**: Added dual-track `PROXYGRAPHICS` handling, `O(1)` anchored legacy decoders across architectural/MEP/annotation/symbol/table classes, inline `object_scale` normalization, and audit fixes across legacy Tianzheng binaries.
- **Unified `DecodedCustomRenderable` Pipeline & Tags `0x04`/`0x08` (`#524`)**:
  - Added `tag == 0x04` and `tag == 0x08` decoders for `TCH_TEXT`, `TCH_DIMENSION2`, `TCH_ELEVATION` (`0x08`), and `TCH_RUPTURE` (`0x08`); unified `inspect`, `query`, `rich_ir/normalize`, and `scene_ir/leaf_visit` via `dec.renderable(...)`.
  - Fixed `TCH_COORD` survey coordinates (eliminated WCS elbow doubling, added horizontal underline shelf with split `X=/Y=` layout), fixed `TCH_AXIS_LABEL` outward bubble rendering (eliminating extreme outlier rays), switched curved walls to deterministic arc tessellation, and emitted merged-edge-suppressed `TCH_SHEET` gridlines + cell text spans.
  - Raised `DEFAULT_MAX_ENABLER_ENTITIES` from `2,000` to `20,000` (keeping `samples` bounded at `16`) and hid internal MEP catalog ID strings (`<name>(hex)-hex`, `TWTSYS(hex)`) from canvas text while preserving bowtie geometry and `TarchEnabler` semantic metadata.
  - Passed resolved document style fonts into non-mutating visual-corner decoding and table extraction, cutting spurious `undecodable_percent_code` warnings on structural drawings by `~98%`.
  - Integrated `TCH_SPACE` and curved `TCH_WALL` polylines into `measure --rooms`, tightened room-name header rejection, required parenthesized SI-unit column headers + numeric data rows for `three_line_open` table exclusion, and added fail-closed corroboration for explicit unitless declared-unit notes.
- **Known Limitations (tracked for next wave)**: `AC1021` MEP `TDBXDATAMAP` UTF-16LE pipe strings, `TCH_OPENING` wall cutouts/swing arcs and stair footprints, angular `TCH_DIMENSION2` degree formatting, filled north-arrow wedge, paper-space `TCH_DIMENSION2` height scaling, remaining unextracted proxies, and upstream `acadrust` issues (`#1687` closed awaiting rev bump, `#1779`, `#1780`).

### Drawing Edits & Writeback (`#423`, `#444`, `#445`, `#456`, `#464`, `#501`, `#510`, `#511`, `#514`, `#516`, `#517`/`#529`, `#527`)

- **Linetypes in Edits (`#492`, `#517`/`#529`)**: `annotate --edit` and `cad.edit` accept the same `linetypes` list as a new drawing and add the linetypes before the operations run. A name that already exists keeps its pattern.
- **Dimension Styles in Edits (`#508`, `#516`)**: `annotate --edit` and `cad.edit` accept the same `dimension_styles` list as a new drawing and add the styles before the operations run. Sizes are drawing sizes, even when the drawing's `Standard` style has its own `DIMSCALE`.
- **Associative Hatch on Existing Outlines (`#505`, `#511`)**: `annotate --edit` can now add an associative hatch to an outline that is already in the drawing, with or without holes, and to an outline that already has a hatch. It was refused with `LOSSY_WRITE_REFUSED: unintended edit`. The outline is reported as modified because it stores a link to the hatch.
- **New Associative Hatch Follows Its Outline (`#512`, `#514`)**: When one edit adds an associative hatch and then moves, rotates or scales its outline, the hatch now moves with it, as a saved hatch does. Before, it silently stayed at the old place. Moving only some of its boundaries in that edit is refused.
- **Dimension Text Position & Arrowheads (`#507`, `#510`, `#527`)**: Dimensions added or moved with `annotate --edit` now place their text at a distance that includes the style's `DIMSCALE`, so the line no longer runs through the text (`#510`); radial and angular custom arrowheads now also honor `dimension_scale(style)` (`#527`).
- **Mirror and Array Text (`#453`, `#464`)**: `mirror` and `array` now accept TEXT and MTEXT. Mirrored text stays readable and covers the mirrored box; with `MIRRTEXT` set to 1 in the drawing, it is reflected, including the attributes of a mirrored INSERT.
- **Extended Data in Mirror, Array and Offset (`#487`, `#501`)**: `annotate --edit` no longer refuses to mirror with the source kept, array, offset or split an object with extended data (XDATA). The new object keeps the data, as with `copy`; data that stores a handle (1005) is still refused. The arc or line that `fillet` and `chamfer` add starts without extended data.
- **AC1009 (R12) DWG Edits (`#374`, `#423`)**: Editing an R12 DWG no longer fails with `LOSSY_WRITE_REFUSED: readback altered … owner(…)`. R12 stores no handles for block records, text styles and layouts, so they are renumbered on every read; readback verification now restores them by name before comparing. Real owner changes, ambiguous names and handle collisions are still refused.
- **ByLayer / ByBlock in Drawing Edits (`#450`, `#456`)**: `color` and `lineweight` of an entity now accept `"ByLayer"` and `"ByBlock"`, and `lineweight` also `"Default"`, in `annotate --edit`, `--create` and `cad_eval` edits. Changing the color of a DWG object that had a color book color is no longer refused.
- **Draw-Order Deletes & Budget Enforcement (`#440`, `#444`, `#445`)**: Fixed deleting entities referenced by draw-order tables (`#444`) and honored the max operation budget in strict transactions (`#445`).

### Measure, Render, Core Correctness, Perf & Architecture (`#377`, `#395`, `#420`, `#427`, `#434`, `#436`–`#438`, `#446`, `#455`, `#459`, `#461`, `#467`, `#470`, `#471`, `#473`, `#475`, `#525`/`#529`, `#526`)

- **Unit and Scale for Rooms and Symbols (`#525`/`#529`)**: `measure --rooms` and `measure --symbols`, and the same modes of `cad_measure`, now use `--unit` and `--scale`. Both were accepted and silently ignored, so room areas and door widths came out in the wrong unit or not at all. They follow the same rules as `measure --loops`, and a `scale` in the drawing context now applies to these modes too.
- **Region in Render Modes That Ignore It (`#526`)**: `render` and `cad_render` now refuse `--bbox` / `--norm` together with `--tiles`, `--preview`, `--split-frames`, `--export-cad-dir` or a `.glb` output. The region was silently ignored and the whole drawing was written; only split-frame PDFs were refused.
- **XREF Origin Placeholder Lines & Local Coord Isolation (`#275`, `#471`, `#473`)**: A `LINE (0,0)-(0,0)` in the model space of an external reference no longer pulls the host drawing's `inspect` / `render` bbox to the origin, matching the existing behaviour for top-level and block-nested lines (`#471`); avoided leaking local coordinates for expanded `INSERT`/`XREF` children (`#473`).
- **Decompiler Colors, `clamp` Panic Guards & Source-Overwrite Refusal (`#434`, `#455`, `#459`, `#470`)**: Preserved explicit entity-level ACI colors across types and blocks (`#455`), guarded inverted/non-finite `f64::clamp` panic sites in title-block, render, and takeoff paths (`#459`, `#470`), and refused to overwrite the source drawing with a derived render output (`#434`).
- **Perf, Fonts, Tiles & Layer Visibility (`#427`, `#436`–`#438`, `#446`)**: Expanded each 3D solid once per inspect request (`#427`), skipped oversized fonts when choosing fallbacks (`#436`), probed scanned fonts without `mmap` and cached misses (`#437`), applied layer rules for blocks on `OFF` layers in `summary` (`#438`), and reset tile parser state after empty CRS XML elements (`#446`).
- **Project Audit & Lexer Refactor (`#279`, `#420`, `#461`)**: Project audit now recognizes concrete / rebar grades, tolerances, drawing scales, equipment tags, ratings and door / window tags written directly against Chinese text (`采用C35混凝土`, `HRB400级`, `比例1:100`) (`#420`); replaced scale, GEODATA, and attribute-tag regexes with deterministic lexers (`#461`).
- **Centralized Environment Configuration & CI/Release Hygiene (`#283`, `#377`, `#395`, `#467`, `#475`)**: `cad-kernel`, `cad-shx` and `cad-sidecar` no longer read environment variables; the CLI, MCP and Python entry points inject `RuntimeConfig` values. Added `MAIYULAO_SHX_DIR` and `MAIYULAO_OCR_SIDECAR` as primary names; `CADPEEK_SHX_DIR`, `CADPEEK_OCR_SIDECAR` and all ablation variables keep working (`#395`, fixed empty-string shadowing in `#467`). Added `cargo-deny` policy and NaN-safe check cleanup (`#377`) and gated release sync-back and MCP Registry publish with independent repository variables (`#475`).

## [12.2.0] - 2026-12-24

**天正 T20/T5/T8 原生解码与精确面积守恒、矢量 PDF→CAD 无损导入与恢复流水线（PR-1..PR-8）、JS `cad_eval` 绘图门面全套补齐（椭圆/样条/填充/关联填充/`cad.path`/反编译 IR）、透明度与 Unicode CMap 渲染修复、`duplicateSegments` R-tree 加速及社区修复合集 · Tianzheng T20/T5/T8 Native Decoding & Exact Area Conservation, Vector PDF-to-CAD Import & Recovery Pipeline (PR-1..PR-8), Complete JS `cad_eval` Drafting Facade (Ellipses/Splines/Hatches/Associative Hatch/`cad.path`/Decompiler IR), Alpha & Unicode CMap Rendering Fixes, `duplicateSegments` R-tree Acceleration & Community Fixes**

### Tianzheng (`TCH_*`) Native Decoding (`#424`, `#432`, `#433`, `#435`, `#439`, `#447`)

- **T20 `TCH_*` Decoders & Exact Stair/Outline Geometry (`#424`, `#432`, `#433`, `#447`)**: Added bounded T20 `TCH` class decoders reusing `tarch_binary` (`#424`); forwarded DWG version and handle bits so `TarchEnabler` invokes T20 decoders (`#432`); shared a single `find_string_stream` scan, emitted exact outlines for `TCH_MOUNTROOF`, `TCH_RECTSTAIR`, `TCH_PARALLELSTAIR`, `TCH_DRAWINGINDEX`, and `TCH_RADIUSDIM`, and decomposed the legacy field decoder into modular helpers (`#433`); emitted T20 stair treads and well rectangles using only stored `handrail_band` fields with full `detail_polylines` bbox/length aggregation in `cad-scene-ir` (`#447`).
- **Unencrypted AC1018 `TCH_SPACE` Rooms (`#435`)**: Added `tarch_space.rs` anchored to `common_payload_start` with exact `cad_kernel::curves::bulge_arc` Green's-theorem area and arc-length perimeter conservation checks (fail-closed on non-AC1018, bad tags, invalid bulges, truncation, or conservation mismatch).
- **Unencrypted AC1018 T5 Walls/Openings & T8 Empty-Prop Openings (`#439`)**: Added `tarch_legacy.rs` decoding `tag == 0x02` (`TArch 5`) straight walls and openings plus `tag == 0x05` (`TArch 8`) empty-property (`0x08`) openings. Encrypted `0x05` walls and `0x04`-property openings remain fail-closed (`None`).

### Vector PDF-to-CAD Import & Recovery Pipeline (`#389`–`#392`, `#397`, `#407`, `#413`, `#417`, `#421`, `#425`, `#431`)

- **Bounded Import, Curve Reconstruction & Recovery (`#389`–`#391`, `#417`)**: Added bounded I/O, `q`-depth guard, multipage handling, and `cad.importPdf`/`saveAs` (`#389`); exact `BezPath` circle/ellipse/spline/biarc fitting and compound `SOLID HATCH` emission (`#390`); collinear dashed/centerline merger and stroked-text ROI clustering in `cad-recover` (`#391`); and sidecar raster image export preserving stream draw order (`#417`).
- **Fidelity, Scale-Adaptive Tolerances & Transparency (`#392`, `#397`, `#413`, `#421`, `#425`, `#431`)**: Fixed pixel-space image coverage and measured glyph cap-height (`#392`); added `Tr=2` dedup, faux-bold filtering, glyph clipping, and shading fail-closed (`#397`); switched to adaptive micro-scale tolerances and measured `width_factor` (`#413`); obeyed ISO 32000-2 zero-length stroke caps, occluder-aware dedup, and hatch polygon dedup (`#421`); preserved PDF `ExtGState` and transparency groups for paths and text (`#425`); and fell back to embedded non-symbol Unicode cmaps when `/ToUnicode` omits CIDs (`#431`). Also verified split-frame PDF outputs per sheet (`#407`).

### JS `cad_eval` Drafting Facade & Compiler/VM (`#379`, `#380`, `#382`–`#388`, `#393`, `#399`, `#404`, `#409`–`#411`, `#415`, `#422`, `#426`, `#428`, `#429`)

- **Full Native Drafting Primitives & Round-Trip IR (`#379`, `#380`, `#382`–`#388`)**: Unified skills, examples, and prompts around the default JS `cad_eval` mode (`#379`); enforced class-method `.d.ts` SSOT and `linearPattern` entity cap (`#380`); added elliptic arcs, C2 clamped-NURBS `splineFit`, and rational `splineControl` (`#382`); added bulge/`EdgePath` hatches, shared builtin patterns, gradients, and boolean chaining (`#383`); exposed drafting primitives, tables, `EntityRef`, snaps, and derive ops (`#384`); attached default style and `text_style` handles to `MultiLeader` (`#385`); added associative hatch creation from `EntityRef` boundaries (`#386`); added `cad.path`, Walton-Meek G1 biarc export, and lossless offset bulges (`#387`); and extended decompiler/IR lifting for new entities and polyline bulges (`#388`).
- **Ergonomics, Snaps, Perf & VM Fixes (`#393`, `#399`, `#404`, `#409`–`#411`, `#415`, `#422`, `#426`, `#428`, `#429`)**: Indexed `duplicateSegments` with per-layer 4D `rstar::RTree` (`#428`); accepted `SnapExpr` as the first point in `line`, `circle`, `arc`, and `insert` overloads (`#426`) and allowed bounded nested `SnapExpr` in `base`/`near` with JS helper validation (`#429`); added `start`/`end` and `text` parameter aliases (`#422`, `#243`); documented Codex CLI MCP registration (`#404`). Fixed `DrawingDoc` methods honoring `cad.open` options (`#393`), `beginEdit` adding every entity of a stroke or split hatch (`#409`), shared query flag rules in `cad.query` (`#410`), `cad.path` arc direction/endpoint (`#411`), `cad-vm` array visibility after `pop`/`shift`/`delete` (`#399`), and `flatMap` element snapshot ordering (`#415`).

### Rendering, Core Correctness & Community Fixes (`#394`, `#396`, `#398`, `#400`–`#403`, `#405`, `#412`, `#414`, `#430`)

- **Full-Frame Alpha Rendering & Safety (`#430`, `#414`)**: Honored stroke and text alpha across full-frame `tiny-skia` and `vello_cpu` (`#430`), and refused silent empty GLB exports for 2D-only drawings (`#414`, `#243`).
- **Extents, Query, Audit, Tables, MCAD & Tiles (`#394`, `#396`, `#398`, `#400`–`#403`, `#405`, `#412`)**: Shared the 4M expansion cap and stopped masking missing bboxes (`#394`, `#373`); stopped stitching schedules whose columns differ in order (`#396`); excluded paper-space area from model-space area rules (`#398`); honored `--include-hidden` in `query --instances` text output (`#400`); stopped reporting gaps after nested chain dimensions (`#401`); converted explicit MCAD tolerances together with nominal values (`#402`); scored non-answerable eval takeoff predictions instead of hiding them (`#403`); kept Leaflet XYZ grids independent of raster tile size (`#405`); and preserved `max-files` coverage warnings in catalog search (`#412`).

### Packaging, Installers & CI/CD (`#378`, `#406`, `#418`)

- **`install.sh` / `install.ps1` Bare Versions (`#418`)**: Accepted `MAIYULAO_CAD_VERSION` without a leading `v` (`12.2.0` as well as `v12.2.0`); previously bare versions failed with HTTP 404.
- **Python sdist & Release Dispatch (`#406`, `#378`)**: Included compiler declarations in the Python sdist (`#406`) and added the optional `skip_macos` workflow dispatch flag for runner-capacity outages (`#378`). `v12.2.0` builds full multi-platform artifacts including macOS (`darwin-arm64` and `darwin-x86_64`).

## [12.1.0] - 2026-12-23

**商业 CAD 渲染与几何对齐根治、原生 `DrawingSession` / 大字体委托 / `exportSpec` 流式导出、`cad-vm` 堆核算与快速 `fill` 加固、内存与写回零重叠、解码/图签/R12 预检修复与 `doctor` 字体诊断 · Commercial CAD Rendering & Geometry Parity, Native `DrawingSession` / BigFont Delegation / Streaming `exportSpec`, `cad-vm` Heap Accounting & Fast `fill`, Memory/Writeback Overlap Removal, Decode/Title-Block/R12 Preflight Fixes & `doctor` Font Diagnostics**

### New Features & Developer Experience (`#324`, `#326`, `#353`, `#357`, `#358`, `#313`, `#322`, `#332`, `#338`)

- **Native `DrawingSession`, BigFont Delegation & Label Obstacle Avoidance (`#358`)**: Added native `DrawingSession` support in the embedded compiler, delegated CJK BigFont handling to `acadrust::shx`, added expansion-bomb caps, and wired label obstacle avoidance.
- **Streaming `DrawingSpec` Export & Node `stdin` (`#324`, `#326`)**: Added streaming `exportSpec` / `base_spec` overlay export in the compiler runtime (`#326`) and `stdin` support in async Node wrapper commands (`#324`).
- **Font Diagnostics (`#353`)**: Added read-only font diagnostics and actionable missing-SHX hints to `doctor` (`#133`).
- **Python API Parity (`#357`)**: `inspect_cad`, `query_entities`, `block_instances`, `stats_drawing`, `audit_drawing` and `diff_drawings` results now carry the top-level `doc_id` that CLI and MCP have returned since 11.5.0, plus `degraded_hints` whenever `degraded_reasons` is present; `inspect_cad` also returns `frames` and `multi_frame` (#274). `diff_drawings` runs the same command as CLI and MCP `diff`, so it also reads `.maiyulao-context.toml` and may return `context_applied` / `elicitation`.
- **CLI `inspect --json` Dedup (`#315`)**: `inspect --json` no longer repeats `elicitation` / `context_applied` at the top level; both appear only under `.inspect`, matching MCP `cad_inspect` and PyO3 (#273).

### Security, VM & Memory Hardening (`#335`, `#342`, `#348`, `#361`, `#364`, `#367`, `#368`)

- **`cad-vm` Heap Accounting & Fuel-Bounded Fast `fill` (`#367`)**: Removed the 1 KiB string exemption, accounted `Object` / `Collection` / `Environment` / `array_holes` and sparse `.length` growth in heap estimates and GC recompute, and added `Heap::try_fast_fill` with prototype accessor/non-writable fallback and exact fuel deduction.
- **Multi-MINSERT Amplification & Expansion Admission (`#361`, `#368`)**: Closed multi-MINSERT amplification and memory-admission bypasses (`#361`). Moved `check_non_pageable_model_budget` onto `inspect` and scene build entry points so `cad.open`, `summary`, `rawEntities`, and `edit` are not charged for unbuilt scenes while keeping fast `ResourceLimit` rejection on deep branching block DAGs under `MAIYULAO_CAD_MAX_EXPANDED=0` (`#368`).
- **Snapshot Reuse & Writeback Budget Split (`#368`)**: `OpenDocHandle::scene()` now reuses its open `CachedCadDoc` snapshot (avoiding disk double-loads above 192 MiB); `rawEntities()` reads `layer_states` directly without building a scene; edit writeback splits `edit working copy` and `edit encode buffer` reservations and drops the encode buffer after `flush()` / `sync_all()` before readback.
- **Byte-Budgeted Font/SHX Caches & In-Process Font Fallback (`#336`, `#342`, `#365`)**: Font cache and SHX registry cache now evict by estimated bytes as well as entry count (#265; defaults 4 fonts / 64 MiB and 8 registries / 128 MiB, configurable via `MAIYULAO_FONT_CACHE_*` / `MAIYULAO_SHX_CACHE_*`). Font fallback scans user/system font directories in-process without spawning `fc-match` (#269; use `MAIYULAO_CAD_FONT` for custom fontconfig dirs). Cached doc-dir SHX discovery, O(1) `ShxFont` budget tracking, and bounded font I/O (`#365`).
- **Concurrency, Soundness & Stack Safety (`#335`, `#348`, `#364`)**: Decoupled `KeyLocks` and `RequestSnapshot` from the Rayon worker pool (`#364`), eliminated `heapless 0.8.0` unsound advisories and suppressed concurrent `malloc_trim` (`#335`), and set an 8 MiB main-thread stack on Windows MSVC (`#348`).

### Rendering, Geometry, Decode & Interop Fixes (`#299`, `#301`, `#323`, `#325`, `#334`, `#343`, `#345`, `#350`–`#352`, `#354`, `#360`, `#362`, `#363`, `#369`, `#370`)

- **Commercial CAD Rendering & Layer Parity (`#352`, `#363`)**: Root-cause fixes for `OFF`/`FROZEN` layer containers and XREFs, Nyquist 0-coverage hatch fill, `INSERT` hatch scaling, wide polylines, text greeking, outlier clusters, 3D Z-buffer ordering, and vertical MText stacking.
- **MTEXT LF Breaks, Pre-2007 TV NUL Invariant, Title-Block & Layout BBox (`#369`)**: Converted raw LF (DXF `^J`) to `\P` and ignored bare CR (`^M`) in `preprocess_mtext_syntax`; enforced trailing `0x00` NUL termination on pre-2007 DWG inline `TV` strings; added `图纸名称` to canonical title-block labels/slots, removed generic `名称` from `CANON_CJK_I18N` to prevent BOM collisions, and consulted `tb_hooks().is_label` in `is_any_key_label`; added `fast_visible_layout_extents` for Model and PaperSpace `summary.bbox`.
- **Interop, R12 Preflight & `ExpansionEstimator` (`#370`)**: Set `$MEASUREMENT` to `1` (metric `mm`/`cm`/`m`) or `0` (imperial `in`/`ft`) on new drawings; added R12 (`AC1009`) dangling `Dimension.block_name` preflight (refuse strict/default, clear with `degraded_reasons` under `--allow-lossy`); tracked `parent_off` in `ExpansionEstimator`'s memo key so layer-`"0"` children inherit `OFF` visibility, and raised `DEFAULT_MAX_EXPANDED_ENTITIES` from `2M` to `4M`.
- **Geometry, Lexers, Title-Block & TArch (`#299`, `#301`, `#323`, `#325`, `#343`, `#345`, `#350`, `#351`, `#354`, `#360`, `#362`)**: Hardened solver DM/QuickXplain and rstar decompiler round-trip (`#323`); reused cached scenes and isolated `INSERT` table scope (`#325`); ignored origin placeholder `LINE (0,0)-(0,0)` in bboxes and unified `3DFACE` visible edge decoding (#275, `#350`); discovered SHX fonts beside drawings (`#351`) and deduplicated `missing_shx_fonts` (`#343`); replaced core and `format_units` fixed regexes with deterministic lexers (#279, `#354`, `#360`); tightened claimed area, title prefix, diagonal pipe bookends, non-axis layer token filter, and formula guards (`#299`, `#301`, `#345`, `#362`).

### Packaging, npm & CI/CD (`#312`, `#327`–`#331`, `#337`, `#339`, `#341`, `#344`, `#346`, `#347`, `#349`, `#355`, `#356`, `#359`, `#365`, `#366`, `#371`)

- **Packaging & Installers (`#329`, `#330`, `#337`, `#339`, `#344`, `#346`, `#347`, `#312`)**: Included `rstar-compat` in maturin sdist (`#347`), hardened npm `postinstall` staging/Windows extraction/signal forwarding/env-key casing (`#312`, `#329`, `#330`, `#346`), reused verified GitHub Release Linux binaries via `Dockerfile.prebuilt` (`#339`), copied `compiler.d.ts` into Docker context (`#337`), and hardened Release/Docker handoff (`#344`). `install.sh` now abandons stalled downloads (< 1 KiB/s for 30s) and falls back to the next source/mirror (`#371`).
- **CI/CD & Repo Cleanup (`#341`, `#349`, `#355`, `#356`, `#365`, `#366`)**: Merged macOS CLI+Wheel jobs per arch (`#349`), skipped macOS in default PR/push CI (`#355`), deduplicated shared dispatch/export/test helpers (-1,780 lines, `#356`), enforced `--locked` across `nightly.yml`/`identity-spike.yml` (`#365`) and `ci.yml` `cargo nextest` (`#359`), and uploaded `linux-cli-release` artifacts on `main` and `workflow_dispatch` (`#366`).

## [12.0.0] - 2026-12-21

**开源协议升级为 `AGPL-3.0-only`、内嵌纯 Rust JS/TS CAD 编译器（`cad_eval` / `cad-vm` / `ezpz` / 原生偏移布尔与两段式标注排版）、无损 XREF 叠加批注、`vello_cpu 0.5.0` 多线程双引擎渲染、`proj4rs` 工业级 GIS 投影、纯 Rust 矢量 PDF 算量与 6 层内核拆包 · License Change to `AGPL-3.0-only`, Embedded Pure-Rust JS/TS CAD Compiler, Non-Destructive XREF Overlay Markup, Multi-Threaded `vello_cpu 0.5.0` Dual-Engine Rendering, `proj4rs` GIS Engine, Vector PDF Takeoff & Core Modularization**

### License Change (`MIT -> AGPL-3.0-only`)

- **Relicensed to `AGPL-3.0-only` (GNU Affero General Public License v3.0)**: Effective starting with **`v12.0.0`**, `maiyulao-cad` (root `LICENSE`, all workspace Rust crates, Python package, npm package, Homebrew formula, and Claude/Codex/Cursor/MCPB manifests) transitions from `MIT` to **`AGPL-3.0-only`**.
- Historical releases `<= v11.7.0` remain under the `MIT` License. For closed-source commercial integration or private commercial licensing, please contact via GitHub Issues. Public test fixtures under `tests/fixtures/` remain strictly permissive/public-sourced.

### Embedded Pure-Rust JS/TS CAD Compiler & Executor (`#244`, `#288`, `#298`, `#318`, `#320`)

- **Default `cad_eval` MCP Compiler Interface & `cad-vm` Bytecode VM (`#298`)**: Embedded the pure-Rust `cad-vm` JS/TS compiler/executor and switched the default MCP profile (`compiler`) to expose `cad_eval` (legacy JSON tool profiles `--profile core|full|aec|mcad|extended` remain available for backward compatibility). Added `#288` hidden-layer tracking and flow-trajectory tracing.
- **AST Preflight, Phase Telemetry, `ezpz` 2D Constraint Solver & `petgraph` Construction IR (`#318`)**: Added static AST preflight checks and structured phase telemetry to `cad-vm`, integrated the pure-Rust `ezpz` 2D geometric constraint solver for parametric sketches, and introduced a `petgraph`-backed `ConstructionIR` dependency graph.
- **Native Offset/Boolean Ops & Two-Stage 2D Label Overlap Layout (`#320`)**: Wired native `i_overlay 9.4` / `cavalier_contours` polygon offset and boolean operations directly into the compiler runtime, and added deterministic two-stage pure-Rust 2D annotation overlap avoidance (`boundary` 1D non-crossing placement + `interior` R-tree conflict indexing with fixed-seed simulated annealing).

### Non-Destructive XREF Overlay Markup (`#302`, `#319`)

- **`annotate --overlay` / `--xref-overlay` (CLI & MCP)**: Added non-destructive XREF overlay markup mode that emits a lightweight overlay `.dwg`/`.dxf` (`is_xref + is_xref_overlay`) referencing the host drawing without modifying a single byte of original Tianzheng or Civil3D files.

### Multi-Threaded `vello_cpu 0.5.0` Dual-Engine Rendering (`#310`, `#316`)

- **Opt-In Dual-Engine Rasterizer (`--renderer tiny-skia|vello|auto`)**: Added a multi-threaded `vello_cpu 0.5.0` rendering backend delivering **4.85x–14.8x** speedup across 44 real-world large drawings, guarded by built-in `<= 16,384` canvas dimension validation and `catch_unwind` automatic fallback to `tiny-skia`.

### Pure-Rust Vector PDF Takeoff & Industrial GIS Projection (`#209`, `#290`, `#314`)

- **Pure-Rust Vector PDF Takeoff Ingestion (`#209`, `#290`)**: Added zero-FFI pure-Rust vector PDF geometry and text ingestion via `hayro-interpret` for unified quantity takeoff without external PDF binaries.
- **Industrial GIS Projection Engine (`#314`)**: Replaced ~439 lines of hand-rolled ellipsoid math in `tiles.rs` with `proj4rs 0.3.1 + proj4wkt 0.2.0`, enabling native WKT1/WKT2 parsing and accurate nationwide CGCS2000, Beijing 54, Xi'an 80, UTM, and US/EU grid projections.

### Core Modularization, Upstream `acadrust`, Industrial Rust Standards & Reliability (`#258`, `#259`, `#260`, `#261`, `#270`, `#272`, `#276`, `#278`, `#281`–`#287`, `#291`–`#297`, `#300`, `#303`–`#306`, `#308`, `#309`, `#317`)

- **6-Layer Workspace Modularization (`#260`, `#292`, `#295`, `#297`, `#304`)**: Extracted standalone L0–L2 workspace crates including `cad-shx` (`#292`), `cad-render-assets` & `cad-runtime` (`#295`), pre-cut cleanup & `build.rs` lock fix (`#297`), and the 50.2k LOC L2 `cad-scene-ir` crate (`#304`).
- **Upstream `acadrust` & Geometry Dependency Dedup (`#308`, `#317`)**: Upgraded upstream `acadrust` by +136 commits to `6657f2f0` (enabling lossless DWG writeback on `sample_AC1018.dwg`) (`#317`), and unified the geometry stack onto `geo 0.34.0 + i_overlay 9.4.0` while deduplicating legacy `i_overlay 4.x` (`#308`).
- **Industrial Rust Standards & P2 Ratchet Gates (`#286`, `#296`, `#300`, `#305`)**: Established the Industrial Rust Engineering Constitution and automated P2 CI ratchet gates (`#296`), achieved **zero** broad `#![allow(...)]` (`#281`) and **zero** workspace production `unwrap()` (`#284`) (`#300`), and burned down P2 standards debt across `#276`, `#278`, `#282`, `#283`, and `#285` (`#305`).
- **Runtime Performance, P0 Concurrency & Writeback Safety (`#303`, `#309`)**: Added global streaming JSON, isolated-pool parallelism, shared-layout split-frames, and krilla/rayon + R-tree bridges (`#303`); eliminated all `thread_local!` (`#261`), unified DXF/DWG lossy writeback guards (`#270`), and bounded 30k+ loop work with cooperative cancellation (`#272`) (`#309`).
- **CLI Diagnostics & Dual-Track CI Acceleration (`#258`, `#259`, `#287`, `#291`, `#293`, `#294`, `#306`)**:
  - `query --type` (MCP `cad_query` `types`) now rejects entity types that are neither known nor present in the drawing with `INVALID_ARGS` (exit 2), listing common valid values and a `did you mean` suggestion (`TXT` -> `TEXT`), instead of silently returning zero rows (`#258`, `#287`). Known types that the drawing lacks (e.g. `3DSOLID`) still return `total: 0`.
  - `annotate --create`: layer `color` is optional and defaults to 7; spec errors in `layers`, `blocks`, `linetypes`, `dimension_styles`, `text_styles` and `layouts` name the element (`layers[1]: missing field 'name'`) and point to `schema annotate` (`#259`, `#287`). The generic `INVALID_ARGS` hint now says to fix the named argument and run `maiyulao-cad schema <command>`.
  - Parallelized `profile.ci` CLI & PyO3 wheel builds, macOS-15 artifact reuse, and parallel pytest (`#291`, `#294`, `#306`), cutting full CI wall-clock from ~32m to ~7–8m (plus `#293` Tier-B v11.7.0 checksum sync).

## [11.7.0] - 2026-12-21

**全引擎单源架构收敛（Wave 1–5 彻底清零老遍历器）、2D 语义房间算量与 0 层炸开符号计数、多源比例共识、天正 `TCH_DIMENSION2` 解码与 Windows/MCP 全面加固 · Full Single-Source Scene Convergence (Waves 1–5), 2D Semantic Takeoff & 0-Layer Exploded Symbols, Multi-Source Scale Consensus, Tianzheng `TCH_DIMENSION2` & Cross-Platform Hardening**

### Single-Source Architecture Convergence (Waves 1–5: `#189`, `#190`, `#192`, `#195`–`#202`, `#210`, `#215`–`#219`, `#225`–`#227`, `#229`–`#231`, `#233`, `#254`, `#256`)

- **Unified Push-Based `SceneWalker` & Zero Legacy DAG Walkers**: Consolidated all analysis, domain, inspection, table/titleblock, dimension/scale, frame, and OLE2 pipelines onto `NormalizedScene` + `cad_kernel::SceneWalker`. Physically deleted `walk_entity_dag_with_ctx`, `walk_entity_dag_with_mat4`, `walk_insert_entities_rec`, and `DagWalkOpts`, and locked permanent P2 gates (`[P2-ZERO-LEGACY-DAG-WALKER]`, `[P2-DOMAINS-NO-RAW-CADDOC]`) with end-to-end adversarial tests covering XCLIP clipping, WIPEOUT occlusion, PaperSpace 1:100 viewports, and 400-cell MINSERT zero truncation.
- **Eliminated Multi-Viewport & Audit Redundant Work**: Shared single ModelSpace expansion across multiple PaperSpace viewports, introduced request-scoped `inspect_cache` / `scene_cache` / `with_doc_scene_scope` deduplication and `CachedCadDoc.layer_states`, and moved `advanced_tables` diagonal header matching onto `entity_rtree` `O(T log N)`.
- **Single Curve, Transform & Writeback Kernel**: Unified curve/bulge/conic discretization, `KernelMat2D`, `leaf_entity_bbox_mat4`, scale-adaptive Class (b) tolerances, and a single checked `WritebackTransaction` gate across `annotate` / `edit` / `create` / `batch_frames` (fixing `0600` output permissions and PDF `bbox` parity).
- **Typed Envelopes & Zero `v7_bridge.rs` / Zero JSON Patching**: Deleted `v7_bridge.rs` and `ACTIVE_RULE_PACK` TLS; migrated CLI/MCP/dispatch/domains onto typed `ResponseEnvelope<T>`, single-point `json_projection.rs` (fixing `--budget-tokens` overflow), and end-to-end typed `CadError` propagation.

### 2D Semantic Takeoff, Scale Consensus & Tianzheng (`#214`, `#228`, `#231`, `#232`, `#234`, `#236`, `#253`)

- **Semantic Room Takeoff & Schedule Reconciliation (`measure --rooms`, `#228`, `#231`, `#253`)**: Rebuilt `aec_rooms` onto a 5-layer `NormalizedScene + RulePack` pipeline with pure-geometry corridor/jamb/door-leaf closure and structural capacity audit, achieving **0.0 pp** lexicon-ablation drop under `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` and **33/36 (91.7%) Within 5% / MAPE 1.26%** on real-world `canteen.dwg`.
- **0-Layer Exploded-Symbol Counting (`measure --symbols`, `#232`)**: Added legend-guided and unsupervised 0-layer exploded-symbol counting shared across CLI and MCP with legend exclusion.
- **Multi-Source Scale Consensus (`#214`, `#236`)**: Replaced single-heuristic scale inference with multi-source voting across graphic scale bars, consistent dimension overrides, directional `DIMLFAC`, and `doorWidthCheck` (extended to fake Meters/Feet/cm headers while filtering dense small MEP elbow arcs).
- **Tianzheng 2007+ `TCH_DIMENSION2` (`#234`, `#188`)**: Added structured measurement decoding and single-source `dimension_chain` rendering for 2007+ `TCH_DIMENSION2` entities and rejected false `TCH_MULTILEADER` leader runs.

### Reliability, Security Bounds, MCP/CLI Parity & Windows Support (`#204`–`#208`, `#218`, `#220`–`#224`, `#235`, `#241`, `#245`, `#248`–`#252`)

- **Windows Cross-Platform Fixes**: Normalized architecture gate paths on Windows (`#248`), fixed `install.ps1` `ExpandString` PATH updates & live-upgrade rollback (`#249`), and fixed Windows SHX font path splitting (`std::env::split_paths`) + dynamic `AutoCAD*/Fonts` discovery (`#250`).
- **Bounded Reads & Pipe Safety**: Capped `.ctb`/`.stb`/`.toml`/`.las` side-file reads at 16 MiB (`#251`), capped JSONL catalog records at 8 MiB (`#252`), and exited cleanly (`0`) on `BrokenPipe` instead of panicking (`#235`).
- **MCP & Core Fixes**: Prevented oversized (>4 MiB) MCP control frames from killing active sessions, truncated error echoes (`#241`), wired `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` ablation end-to-end with `format_units.rs` English allowlist gates, surfaced rejected HATCH spline edges in `warning_counts`, detected mid-request XREF rewrites (`InputChanged`), labeled `unfiltered_scope` on filtered health reports, and attached `degraded_hints` to hidden `loops`/`stats` commands (`#245`).
- **Eval Harness (`#257`, eval-only, not shipped)**: Added pinned v11.6.0 baseline tooling, strict per-key `json_parity.py`, 11 construction-truth tasks with `ezdxf` graders, and `--arm code_js` / `pi-cli` evaluation support under `scripts/eval/agent_ab/`.

## [11.6.0] - 2026-12-19

**项目级一致性校核、可验证编辑闭环、天正 AC1018 解码与内核单源无 unwrap 加固 · Project Consistency, Verified Edits, Tianzheng AC1018 Decoding & Unwrap-Free Core Hardening**

### Project Graph & Consistency Auditing (`#165`, `#167`)

- Every entry of `project_graph.sheets` in `audit <dir>`, `audit <file.dst>`, `inspect <file.dst>` and `inspect <dir>` results carries the drawing's own `doc_id` as its first key; sheet-set entries whose drawing was not loaded have `doc_id: null`. `inspect <dir>` results add `project_graph.sheets`, reduced exactly like `audit <dir>`: every drawing is read with the automatic layout and rotation whatever `--layout` and `--no-rotate` say (they still apply to the catalog rows), and sheet sets (`.dst`) found in the directory apply their numbers and titles and add their entries, so the sheets match `audit <dir>` for the same drawings. A `.dst` that cannot be parsed is counted in `project_graph.failed_files` instead of failing `inspect <dir>`. `project_graph.sheets_count` includes those sheet-set entries, and `project_graph.failed_files` counts drawings that could not be reduced plus unparsable `.dst` files, not catalog rows that fail only under the requested `--layout` or `--no-rotate`.
- `inspect <dir>` (MCP `cad_inspect` on a directory) now reports `max_files_truncated(limit=N,total=M)` in `degraded_reasons` when `--max-files` (MCP `max_files`) skips drawings; the hidden `batch` catalog reports it too. Previously the truncation left no trace.
- `audit <dir>`, `audit <file.dst>` and `inspect <file.dst>` now read each drawing's authoritative title block (the one `inspect` reports), over model space and every paper layout. `project_graph.sheets[].drawing_no` comes only from that title block or from the sheet set's `Number`. When no title block gives a number, or the title blocks that decide it disagree (those of the active layout first, otherwise those of the other layouts), it is `null` (previously `""` or a value guessed from loose text; a drawing number written as loose text outside a title block is no longer picked up) and the sheet carries `drawing_no_reason` (`title_block_absent` or `title_block_conflict`). Sheets with a number carry `drawing_no_source` (`{kind, layout, frame_index}`, `kind` is `title_block` or `sheet_set`).
- In directory and `.dst` results, `project_graph.sheets[].file_path` and `failed_files[].file_path` are relative to the audited directory or to the folder of the `.dst`, with `/` separators. Sheet-set entries that point outside that folder report `<outside>` and unresolved ones `<missing>`; those drawings are never loaded and absolute paths are never printed. A `.dst` given by a relative path now applies its sheet numbers and titles.
- `audit <dir>` walks directories like `inspect <dir>`: hidden directories, `node_modules`, `target`, `__pycache__` and symbolic links are skipped and unreadable directories add `skipped_unreadable_dirs(N)`. The existing limits of 2000 files and 32 directory levels now add `project_graph_limit_reached(files=2000)` or `project_graph_limit_reached(depth=32)` to `degraded_reasons` instead of truncating silently. A `.dst` that cannot be parsed still fails the whole audit. Drawings whose frame detection fails add `frame_detection_failed(N)`.
- `audit <dir>` and `audit <file.dst>` accept `--max-files N` and `--no-recursive` (MCP `cad_audit`: `max_files`, `recursive`) with the same defaults as `inspect <dir>`; `--no-recursive` applies to directories only (`.dst` sheet sets ignore it) and single-drawing audits ignore both. Results add `members_total` (drawings to check before the limit) and `members_checked` (drawings read after the limit, including those that fail to load) after `sheets_count`, and report `max_files_truncated(limit=N,total=M)` when drawings are skipped. `--max-files` counts drawings, including those referenced by a `.dst`, but not `.dst` files.
- `audit <dir>` and `.dst` project graph heuristics (discipline, sheet role, design parameters, schedules, equipment tags, detail callouts, door/window tags) moved from cad-sidecar to the domain layer. Default output is unchanged; `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` now also turns them off (role `unknown`, discipline `general`, empty parameter, schedule and callout lists). Used on its own without the domain layer, the cad-sidecar project graph now reports structure only (no drawing number or title read from text) and the crate no longer depends on `regex`.
- Loop noding: when both the pair-check budget and the split budget would be exceeded, measure/loops/audit now always report `loop_noding_budget_exceeded(..., pair_limit=N)`, independent of `RAYON_NUM_THREADS`; single-threaded runs that reported `split_limit` in this case now report `pair_limit`. The working-set reservation for split parameters no longer depends on the thread count.
- `audit <dir>` and `audit <file.dst>` add `project_consistency` (scope `provided_inputs`): sheets per drawing and layout, findings for a sheet index that lists missing sheets, sheets missing from the index, index/title block title mismatches, duplicate drawing numbers and differing project/company values (grouped by value, no majority vote), dangling references found only from sheet field codes, two- or three-attribute blocks and `label/sheet` texts (`dangling_refs[].evidence_level` is `E1`, `E2` or `E3` respectively), plus `not_evaluated` and `coverage`. `MAIYULAO_DISABLE_PROJECT_CONSISTENCY=1` sets it to null with `project_consistency_unavailable_reason: "disabled"`; other keys are unchanged. Index tables on paper layouts that a model-space inspect merges in are attributed to their own layout.
- Avoid inferring missing sheets in project consistency checks after member truncation (`#167`).

### Verified Edits & Query Ordering (`#176`)

- For entities at the same anchor (for example a block inserted twice at one point), `query` now keeps drawing order, so `inspect` texts and `query --type ANY_TEXT` pages now use the same order and paging with `--offset` matches `inspect`.
- `annotate --edit` `set` operations accept `expected_old` (`value`, `text_override`, `attributes`): the current values are compared before the change and a mismatch refuses the batch with `InvalidArgs: operations[i]: expected_old mismatch: ...`; nothing is written. `value` also accepts the decoded text `query` returns; `text_override` treats `""` and `"<>"` alike.
- Edit `impact.details` before/after facts now include TEXT/MTEXT `text`, INSERT `attributes` and DIMENSION `text_override`.
- Edits accept optional `expected_changes` (`modified`/`added`/`removed`, handles or batch IDs). `added`/`removed` must equal the top-level Model handle-set difference between source and staged file and `modified` must match both readback and `diff`; a difference refuses publication with `EXPECTED_CHANGES_MISMATCH` listing all three sets, and edits diff cannot confirm (invisible-layer entities, lineweight/linetype, unresolved curves, more than 500 modified) are refused with `CLOSED_WORLD_UNVERIFIED`. Results report `closed_world` (`basis: readback+diff`). diff shares the reader with the writer, so this is an invariant, not an independent oracle.
- `scripts/eval/edit_oracle.py` checks fixed edit samples with ezdxf (DXF in CI); `--dwg` converts through ODA in the nightly workflow when the ODA secret is configured.
- `scripts/eval/edit_fidelity_spike.py` re-measures public-DWG edit fidelity; F-005 verified edits is downgraded to SHOULD, see docs/drawing-edit-plan.md.
- L4 agent-in-the-loop: `tests/fixtures/eval_agent_tasks.jsonl` (30 dev tasks) and `scripts/eval/agent_task_eval.py` (replay and claude-cli backends; tracks tokens, tool calls and wrong-tool rate; not part of CI or release gates).
- `scripts/eval/area_attribution_report.py` attributes area divergences to primary classes A–F and subclasses A1–A9 on public and synthetic inputs; reports stay local under `.oracle_eval/`.
- Regression test `cli_edit_closed_world` pins that a single TEXT edit of torture_master.dxf diffs as exactly one modified entity while the SPLINE fit-point to control-point rewrite stays unchanged.

### Tianzheng AC1018 Decoding (`#157`, `#164`, `#168`, `#171`)

- Decode AC1018 (DWG 2004) inline single-byte bitstream strings for Tianzheng entities (`#157`).
- Extract AC1018 water pipe geometry and column `ReadPoly2D` contours structurally with synthetic bitstream verification (`#164`).
- Add rotation-artifact structural discrimination for AC1018 inclined pipes, lifting pipe decoding rate from 82% to 91% (`#168`).
- Decode legacy `TCH_DIMENSION2` dimension chains using fixed-offset layout and mirror-pair verification (`315/363`) (`#171`).

### XREF, Rendering, CLI/MCP/Python & Contract Fixes (`#155`, `#162`, `#166`, `#169`, `#170`, `#172`–`#175`, `#177`–`#182`)

- **XREF & Query (`#155`, `#162`, `#175`, `#177`, `#178`, `#182`)**: Report honest diagnostics for missing XREF files and circular chains (`xref_cycle_truncated`), centralize `NormalizedScene::xref_cycle_count` (`#155`); decode DXF Unicode escapes in dimension labels (`#162`); disclose text query page preview limits in CLI output (`#175`); expose block definitions in Python `INSERT` queries (`#177`); pass dash-prefixed CAD search text literally in the Node CLI wrapper (`#178`); report display text for exact attribute source in `query` (`#182`).
- **Rendering, Geometry, Annotate & Exports (`#172`, `#173`, `#174`, `#179`, `#180`, `#181`)**: Ignore zero-chord bulges in native polyline `measure` length (`#172`); respect concave viewport clips in label exports (`#173`); support creating closed polylines with two curved vertices in `annotate` (`#174`); reject crop options ignored by split-frame PDF export (`#179`); reject CSV export for unsupported projections in `stats` (`#180`); preserve wide polyline fills at crop boundaries during rendering (`#181`).
- **Schema, MCP & Installer (`#166`, `#169`, `#170`)**: Document `inspect` visible entity counts in JSON schema (`#166`); declare four numeric coordinates for MCP bounding boxes (`#169`); warn in installer scripts when `PATH` resolves to a different binary (`#170`).

### Architecture Hardening, Dependencies & P2 Ratchets (`#183`–`#186`)

- **Typed errors, unified dispatch & `SceneMat2D` (`#184`, `#185`)**: Unify CLI/MCP typed request dispatch and `CadError` classification, migrate `command_dispatch` to typed `CadError` eliminating 7/8-tuple shells (`#185`), extract `DocViewContext`, unify `SceneMat2D` affine transforms across `scene_ir` and `render`, split `visit_leaf_entity` and `emit_entity`, and unify solid/mask/conic/polyline extractors (`#184`).
- **Production `unwrap()` elimination & P2 CI ratchets (`#183`, `#186`)**: Eliminate remaining production `unwrap()` sites across Rust modules (`#183`, `#184`, `#186`) and enforce global monotonic P2 architecture ratchets in `verify_architecture_gates.py` (`#186`).
- **Dependencies & protocol cleanup**: Upgrade `pyo3` to `0.29` and `lopdf` to `0.42`; unify `EnablerRegistry` truth and close the 11.5 legacy cursor window; add GitHub Actions concurrency auto-cancel and consolidate macOS dual-arch CI jobs.

## [11.5.0] - 2026-12-19

**文档身份、MCP 2025 结构化协议、原生构图扩展与单源架构升级 · Document Identity, MCP 2025 Structured Output/Resources/Prompts, Native Drafting & Single-Source Kernel**

### Document Identity, MCP 2025 & Diagnostics (`#80`, `#158`)

- Add a top-level `doc_id` to `inspect`, `query`, `measure`, `render`, `audit` and `diff` results in the CLI and MCP. It follows `ok`. For drawings without XREFs it equals the 11.3.1 `snapshot_version`.
- Drawings with XREFs now report a `v2:` identity. It stays the same when the drawing and its XREFs are moved together to another folder or drive, and changes when any XREF file changes. `query` returns the same value as `snapshot_version`.
- Paging cursors (`snapshot_version`) issued by 11.3.x for drawings with XREFs are still accepted in 11.4.x. From 11.5 they return `INPUT_CHANGED`; restart from offset 0. `query` with JSON output (MCP and `--json`) now checks the cursor after running the query, so errors from the query itself (for example `STALE_SOURCE` for an outdated `source` reference) are reported before `INPUT_CHANGED`, and a stale cursor fails only after the query has run.
- `source_ref` values issued by 11.3.x for drawings with XREFs return `STALE_SOURCE`; run `query` again. References for drawings without XREFs are unchanged.
- The opt-in measure disk cache (`CADPEEK_MEASURE_CACHE_DIR`) starts cold once after upgrading.
- `diff` reports the identity of `file_b`. The identity of `file_a` is not exposed.
- Directory and `.dst` results report `doc_id: null` at the top level. Files listed by `inspect <dir>` carry their own `doc_id` (`null` when a file fails). Sheets listed in `.dst` results, and per-drawing entries when `audit` runs on a directory or `.dst`, do not carry `doc_id` yet.
- MCP: when a client negotiates protocol 2025-06-18 or later, `tools/list` adds an `outputSchema` to the seven core tools and their successful results add `structuredContent`, byte-for-byte the same JSON as the text block. Error results, other tools, 2024-11-05 clients and sessions without `initialize` are unchanged. Set `CADPEEK_MCP_STRUCTURED=0` to turn off `outputSchema` and `structuredContent` only; other additions such as `doc_id` are not affected.
- MCP: one tool result is now limited to `CADPEEK_MCP_RESULT_MB` (default 6 MiB). The effective limit is the smallest of this value, `CADPEEK_MCP_OUTPUT_MB` and 32 MiB, and it counts the whole JSON-RPC frame, including `structuredContent` and image data.
- Behavior change: a read-only result larger than 6 MiB, which v11.3 returned in full up to about 64 MiB, now comes back as an `isError` tool result with `error_code` `OUTPUT_TOO_LARGE`, `result_bytes`, `limit_bytes` and a `degraded_hints` entry. Set `CADPEEK_MCP_RESULT_MB=64` to get v11.3 behavior back for results up to 32 MiB; results between 32 MiB and 64 MiB are always rejected. Sessions that negotiate 2025-06-18 or later count a result twice (text and `structuredContent`), so they also need `CADPEEK_MCP_STRUCTURED=0` to get v11.3 behavior back.
- Calls that already wrote files (`out`, `csv_dir`, `save_context`, annotate, directory inspect) return a compact receipt with `executed`, `output_truncated` and `omitted` instead of failing. MCP `cad_annotate` results and errors now always include `executed`; it is `true` when the server cannot tell whether a file was written, for example after an internal panic. Successful `annotate --json` output (including `--create` and `--edit`) and Python `create_drawing` and `edit_drawing` results include it too; CLI `--json` errors and Python `annotate_drawing` results do not. Capacity contention still returns JSON-RPC error -32002.
- Results of `inspect`, `query`, `measure`, `render`, `audit` and `diff` that carry `degraded_reasons` now also carry `degraded_hints` right after them, at the top level and in each entry of `layouts_inspected` and `layouts_data`: one entry per reason, in the same order, with a stable `reason_code`, a short message without paths, and `suggested_call`. Other nested objects (such as `layout_diagnostics`), `annotate` results and the hidden `loops` and `stats` commands (MCP `cad_loops` and `cad_stats`) do not carry them yet. `maiyulao-cad schema --json` lists every reason code under `reason_codes`. The meaning of a published code never changes; new codes are only appended.
- MCP `OUTPUT_TOO_LARGE` results suggest a narrower call (`budget_tokens`, `limit`, `include_points`, `include_vertices`, `max_anomalies` or one layout) when the request itself can be narrowed; otherwise `suggested_call` is null.
- MCP resources: `resources/templates/list` returns six fixed read-only templates (`maiyulao-cad://inspect/{+file}`, `maiyulao-cad://query/texts/{offset}/{+file}`, `maiyulao-cad://measure/{+file}`, `maiyulao-cad://audit/{+file}`, `maiyulao-cad://audit/project/{+path}`, `maiyulao-cad://diff/{file_a}/{+file_b}`). `resources/read` runs the matching tool through the same worker queue, result limit and cancellation as `tools/call` and returns the same JSON text. Paths must be absolute and percent-encoded; every `%XX` in a path is decoded, so a literal `%` must be sent as `%25`. Unknown URIs, targets a template does not read (a directory for inspect, a directory or `.dst` file for audit, a drawing for audit/project) and missing files return -32002 (Resource not found); other tool errors return -32603 with the tool error in data. `resources/list` is empty, and `cad_render` and `cad_annotate` have no resource form because they write files.
- MCP prompts: `prompts/list` and `prompts/get` offer six workflow guides (`read-drawing`, `check-project`, `edit-and-verify`, `measure-quantities`, `triage-degraded`, `diagnose-setup`). They only describe which tools to call with which arguments; the server runs nothing for a prompt.
- `doctor --json` adds `identity_fastpath`, `cache_budgets`, `xref_policy`, `mcp`, and `ablation`; engine versions and `engines.parser_git_rev` / `engines.font_raster` are derived from `Cargo.lock` at build time.
- MCP: `CADPEEK_MCP_RESULT_MB=0` now means the default 6 MiB; protocol negotiation picks the newest supported version not later than the requested date; `resources/read` without a string `params.uri` returns `-32602`; `inspect --budget-tokens` preserves key ordering and retains explicit `--layout` (with shell-safe quoting fallback) in `retrieval_hints` (`#158`).

### Native Drafting, Query & Geometry (`#84`, `#88`, `#89`, `#92`, `#127`, `#153`, `#161`)

- **Native `POINT`, `WIPEOUT` & rotated linear dimensions (`#89`, `#153`, `#161`)**: Support native `POINT` creation/editing (`$PDMODE`/`$PDSIZE`), native `WIPEOUT` polygon creation/editing (`wipeout_frame`, `show_frame`) with far-origin local-origin area accuracy and transparent PNG tile clipping (`#84`), rotated linear dimensions (`rotation_deg`, `dim_line_point`, `text_middle_point`, `ext_line_rotation_deg`), AutoCAD `U+00D8` (`Ø`) diameter sign normalization (`#161`), and full declarative JSON Schema coverage (`#153`).
- **`query --include-blocks` & lossless block rebuild**: Export block definitions on demand via `--include-blocks` and preserve stored `HATCH` pattern origins (`#88`, `#127`) and exact closed two-vertex polyline leg lengths (`#92`).

### Tianzheng Enabler Plugin & CJK/SHX Rendering (`#116`, `#119`, `#120`, `#137`, `#147`, `#154`, `#159`)

- **Tianzheng `CustomObjectEnabler` migration (`#116`, `#147`, `#159`, `#160`)**: Migrate Tianzheng (`TCH_*` / `TDb*`) decoding into the production `EnablerRegistry` plugin facade (`TarchEnabler`) with T20 v9 pipe polyline/property decoding and multiline callout rendering + viewport anchor clipping, while ignoring zero-instance DXF `CLASSES` registrations in fallback detection without adding vendor lexicons to the core kernel (`#159`).
- **CJK font discovery, SHX BigFont fidelity & missing-glyph degradation (`#119`, `#120`, `#137`, `#154`)**: Fix CJK system font auto-discovery (`#119`), flag uncovered font glyphs as degraded with remediation hints (`#120`), retain BigFont subshape strokes at shape terminators (`#137`), and strip uniform BigFont record prefixes gated strictly on file-level unanimity (`#154`).

### Architecture Consolidation, Engine Upgrade & Hardening (`#82`–`#91`, `#122`–`#138`)

- **Single-source kernel consolidation**: Unify 10 parallel recursive block traversals onto `cad_kernel::walk_entity_dag_with_ctx`, converge Class (b) geometry tolerances onto `cad_kernel::ScaleContext`, replace character-length titleblock heuristics with a pure 2D table-structure classifier, and preserve clip-space `XCLIP` scale invariance.
- **Upstream `acadrust` upgrade (`0406cd75`)**: Upgrade `acadrust` (+474 upstream commits: DWG double post-read fix, ~13% faster DXF parsing, UTF-8/overflow hardening, XREF block record retention, native `DimStyle::with_overrides()` `DIMPOST` code 3 support, and viewport `AnnotationScale`), removing obsolete local workarounds.
- **CLI/MCP/Python & release hardening (`#82`, `#83`, `#85`, `#87`, `#91`, `#122`–`#124`, `#135`, `#138`)**: Retry transient Unix `ETXTBSY` in `cad-sidecar` and Python thread-pool initialization, enforce spatial filter rejection in directory search, honor named layouts in directory queries and zero `max_anomalies` caps in MCP audit, count opaque AEC entities by retained class, surface `inspect` text caps before rows, and verify MCPB metadata before Registry publishing.

## [11.4.1] - 2026-12-18

### Features & Engineering QA

- **Native Tianzheng binary annotation decoding (`#106`)**: Decode bit-packed `TCH_TEXT` / `TCH_MTEXT` payloads, sparse property tables, compressed coordinate triples, superscript notation (`m^U2^U` → `m²`), and elevation markers directly via the `protocol` domain hook across `inspect`, `query`, and `render` without requiring ObjectARX or T3 conversion.
- **Scale-adaptive dimension anchor & chain closure audit (`#53`)**: Add `dim_anchor_anomalies` (`anchor_snap_drift`, `anchor_orphaned`) and `dim_chain_anomalies` (`chain_gap`, `chain_overlap`) to `audit` (CLI & MCP parity with `max_anomalies` truncation and axis-grid enrichment).
- **Truthful MCP tool annotations (`#112`)**: Emit MCP 2025-03-26 `annotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`) for all 21 tools from the single `CommandSpec::to_mcp_tool_json` projection point.
- **Structured `MULTILEADER` / `DIMENSION` / `HATCH` geometry (`#62`, `#63`, `#65`)**: Consolidate entity geometry extraction into `entity_geom/{leader,dimension,hatch}.rs`, eliminating phantom `[0,0]` bbox origins, exposing typed `*D` block graphics, and exporting classified `HATCH` boundary loops with consecutive duplicate ring-vertex normalization.
- **Multi-sheet framing, fonts & split rendering (`#59`, `#67`, `#68`)**: Split tiled multi-sheet frame containers, support directory `-o` with `--format jpg|pdf` in `render --split-frames`, and expose configurable `font_file` / `bigfont_file` / `text_styles` in `annotate --create` alongside Linux user font directory scanning.

### Bug Fixes, Scale & Release Infrastructure

- **1M-entity flat drawing admission fix**: Charge the block-expansion estimator step budget (`MAX_ESTIMATOR_STEPS`) only inside unmemoized `block_cost` traversals so flat drawings with ≥250k top-level entities no longer saturate to `u64::MAX` and fail with bogus `ExpansionBudgetExceeded`.
- **Measurement, query & title-block accuracy (`#72`, `#77`)**: Report unit conflicts in lengths-only measurement, preserve source widths for 2D polylines, honor `--offset` for ranked symbol matches, normalize MCP enum values, and improve line-frame title-block labels, narrow MTEXT dates, and table-header pairing.
- **Architecture & release channels (`#78`, `#93`–`#98`, `#113`–`#115`)**: Split `scene_ir.rs` into cohesive submodules (`types`, `cache`, `viewport_anno`, `wipeout`, `query_engine`, `planar_cycles`, `area_engine`, `paperspace_measure`, `xclip`, `layer_table`, `mat2d`, `units_fonts`), add native `linux/amd64` + `linux/arm64` GHCR multi-arch Docker publishing, and automate Tier-B installer sync-back and MCP Registry publishing.

## [11.4.0] - 2026-12-17

**精准构面、原生关联编辑与全管线安全加固 · Exact Curve Topology, Associative Editing & Cross-Pipeline Hardening**

### Geometry, Measurement & Net-Area Conservation

- **Exact closed planar contours & conic containment**: Detect geometrically closed 2D polylines (`LWPOLYLINE` / `POLYLINE`) in placement space without mutating open lengths, preserve pre-translation world origin magnitude in unit-disk containment margins, and prove inscribed ellipse/polygon containment analytically via $2\times 2$ SVD + division-free monotone bisection.
- **Spline cuts, sparse loop workspace & deterministic loop budgets**: Integrate verified spline cuts, sparse line topology planning, simple array pagination, length-basis reason breakdowns, 360-degree full-circle arc boundary handling (`#39`), and deterministic closed-loop work budgets (`MAIYULAO_CAD_LOOP_BUDGET_MS` / `CADPEEK_LOOP_WORK_BUDGET`) that degrade cleanly to `area_certainty: "partial"` while preserving exact linear lengths (`#34`).
- **Unified canonical geometry services**: Consolidate 3D Arbitrary Axis Algorithm OCS normal transforms (`#28`, `#42`), `block_base_point` resolution (`#29`), `effective_child_layer` `"0"`/empty-layer inheritance (`#47`), canonical `check_block_expand` block-DAG traversal & frozen-layer estimator guards (`#22`, `#44`), `ScaleContext` scale-adaptive geometry tolerances (`#43`), unified `resolve_dimension_text` (`DIMLFAC` + empty `<>` handling, `#48`), and script-aware `estimate_cad_text_width` (`#46`).
- **XREF & GIS parity**: Unify host/nested XREF frozen/off/nonplot layer overrides and polygonal/inverted `XCLIP` clipping across `inspect`, `render`, `measure`, and `audit` (`#32`), memoize multi-insert XREF preparation, and bridge `AcDbGeoData` v1/v2/v3 across DWG/DXF versions (`#39`).

### Native Safe Editing, Drafting & Sheet Plotting

- **Ordered drafting, parametric openings & PDF sheet plots**: Draft native circular paths, line corners/breaks, group placements, point snaps, dimension links, one-way parametric geometry, and physical paper-space PDF sheets across CLI, MCP, and Python.
- **Lossless associative `HATCH` transforms & edit evidence**: Support bidirectional `Entity <-> HATCH` associative boundary similarity transforms (`move`, `rotate`, `scale`) with single-boundary auto-propagation, `query --dependencies` inspection, large-coordinate (`±1e9`) edit evidence assertions, and canonical `ByLayer` linetype writeback conservation.

### Cross-Verb Precision, True-Color Surface & Resource Control

- **Full-precision coordinates & 24-bit True-Color RGB**: Emit full finite `f64` coordinates in `inspect` matching `query` (`#41`), preserve 24-bit True-Color `"rgb": [r, g, b]` across entity/block/layer inheritance in both `inspect` and `query` (`#45`), recover R14 dynamic-block owner indirection (`ACDBDYNAMICBLOCKTRUENAME2`, `#27`), and surface dropped degenerate conics and missing XREFs in `degraded_reasons` (`#35`).
- **Calibrated DWG memory budget & preflight safety**: Eliminate `RLIMIT_AS` headroom double-charging, calibrate preflight DWG working-set estimation without raising the `1,536 MiB` default budget, enforce the `512 MiB` preflight cap before binary DXF early return (`#26`), and classify invalid non-`AC10xx` containers as `PARSE_ERROR`.

### MCP Security, Packaging & Supply-Chain Verification

- **MCP framing, output sandboxing & schema contract**: Strip leading UTF-8 BOM and recover cleanly with JSON-RPC `-32700` / `-32600` on malformed first lines (`#23`), exit non-zero on oversize frames (`#33`), enforce symlink-safe output directory sandboxing (`--workspace`, `--allow-external-output`, `#25`), guard `labels_json` against clobbering existing non-labels files (`#24`), and enforce server `--allow-external-xrefs` as a hard security ceiling (`#31`).
- **7-platform SHA-256 verification & provenance**: Prevent npm wrapper `PATH` self-recursion (`#30`), eliminate coarse filesystem timestamp races in `FileVersion` (`#36`, `#40`), extend pinned SHA-256 verification to Windows 7 (`windows-x86_64-win7.zip`) and CI downloads with least-privilege job permissions (`#36`, `#40`), and document SHA-256 fixture provenance (`#37`, `#38`).

## [11.3.1] - 2026-12-16

**绘图与编辑 · Draw and edit DWG / DXF**

用 `maiyulao-cad annotate --create examples/apartment.json -o apartment.dwg --json` 绘制可编辑户型图。把输出后缀换成 `.dxf` 可生成 DXF。每个 CLI 压缩包都附带户型图和详图示例。

Create editable drawings from JSON with the CLI, MCP or Python. Use snapshot-checked edits to modify existing Model entities. The included plans demonstrate layers, dimensions, blocks, native curves, hatch fills and paper-space detail sheets.

[Drawing guide](https://github.com/daugf2527/maiyulao-cad/blob/v11.3.1/examples/drawing.md) · [Preview](https://github.com/daugf2527/maiyulao-cad/blob/v11.3.1/examples/apartment.jpg)

This release includes the changes from the unpublished 11.3.0 build and restores the missing geometry dependency in the Python source distribution.

- Count blocks with `measure --only blocks` or total Model lengths with `measure --only lengths`. Both CLI and MCP can skip the area solver for these requests.
- Reuse default Model geometry across measurements, loops and audits. Concurrent requests can share the same computation. Set `CADPEEK_MEASURE_CACHE_DIR` to a private directory to opt into cross-process CLI report caching.
- Improve spline and arc calculations, area unions and coordinate handling. Report incomplete results and missing fonts more consistently.
- Fix XREF classification, scope title blocks and schedules to their sheets, preserve sheet notes and improve table stitching, room extraction and mechanical tolerances.
- Restore Intel Mac CLI and Python wheels. The Linux x86_64 MCP bundle now ships in the same checksum list as the other downloads.

## [11.2.1] - 2026-12-15

This release includes the measurement, geometry and raster format changes from the unpublished 11.2.0 build.

- Keep title block attributes within their own sheet and leave unfilled titles blank.
- Respect host drawing layer visibility, preserve raster alignment in cropped exports and keep SVG drawing order.
- Align paper space measurements with audit results. Avoid reporting verified square metres when units are unknown.
- Improve curved wall measurements, ISO fit data, decimal comma parsing and repeatability across runs.
- macOS downloads for this release cover Apple Silicon. Intel Mac users can continue using v11.1.0.

## [11.2.0] - 2026-12-15

### Measurement and geometry

- Follow a `source_ref` from `query` to `measure --source` or `render --source` in the same layout. Inspect the contributing entity or highlight its projected path in a PNG.
- Fixed missed intersections across spline spans, incorrect hole deductions when circles or ellipses cross straight boundaries, and area discrepancies in narrow loops and clipped viewports.
- Reused curve and polygon libraries across extraction, containment and measurement. Large or ambiguous regions retain the previous face traversal when the library cannot verify edge provenance or stay within budget.
- The `net_area_error` record separates output rounding from geometric uncertainty. Check units, source geometry and degradation warnings before relying on quantities.

### Rendering and compatibility

- CLI `render --format` and MCP `cad_render.format` now honor PNG and JPEG selection. `-o view.jpg --format png` writes `view.png`. Read `out_path` for the actual file. Unsupported raster suffixes such as `.webp` now fail unless an explicit supported format replaces them. Omit the raster format for PDF, SVG, GLB and split frames. Thanks to @kanalia7355 (#18).
- Added 81 integration tests for cross-command agreement, deterministic output, pagination, CLI/MCP parity and geometry. Thanks to @tqsJohn (#1).
- GitHub builds exercise standalone binaries on DWG and DXF inputs across Linux, Windows and macOS.

### Known limits

The pre-release comparison found 18 drawings outside tolerance among 364 DXFs with stable independent area references. Complex curve contacts and large partitions still need review. Agreement between commands alone cannot establish accuracy. Use an independent check for critical quantities.

## [11.1.0] - 2026-12-11

### Unified Workspace Wiring: Epistemic Elicitation, Native AutoCAD Enablers, Standards & Sidecar Intelligence
- **Unified Project Context & `.maiyulao-context.toml` Memory (`v7_bridge.rs`, `cad-plugin-api`)**: Wired `--context <JSON_OR_PATH>` and `--save-context` across `inspect`, `query`, `measure`, `render`, and `audit` (both CLI and MCP), auto-discovering `<dir>/.maiyulao-context.toml` and applying `context_verified` unit/scale/domain priors directly to `measure` and `audit`.
- **Non-Blocking Epistemic `elicitation` Envelope**: Evaluates `diagnose_scene_ambiguities_with_pack` across verbs (zero questions on `render` unless missing `.shx`/XREF/encoding) while preserving `--fields` and `--budget-tokens` contracts.
- **AutoCAD Native Enablers, Standards & Sidecar (`cad-enablers`, `cad-standards`, `cad-sidecar`)**:
  - Wired dynamic blocks, evaluated DIESEL/ACAD fields, vertical AEC/Civil3D/Map3D classes, annotative scales, DB integrity audit, and overlapping duplicate block detection into `inspect`, `query --instances`, `measure`, and `audit`.
  - Added direct `.dst` Sheet Set inspection and multi-sheet `ProjectGraph` contradiction & dangling-callout detection on directories and `.dst` files in `inspect` and `audit`.
  - Added `--standards <PATH>` (`.dws`/`.dwt`/`.toml`), `--layer-state <PATH>` (`.las`), and `--lisp <EXPR>` read-only AutoLISP probe to `audit` (CLI & MCP), plus exploded stroke-text detection on `inspect`.

## [11.0.0] - 2026-12-11

### First-Principles Kernel Convergence & Protocol Hardening (v6 Architecture)
- **Explicit Per-Document `DocDecodeCtx` & Zero-Config SHX (`decode_ctx.rs`, `shx_font.rs`)**: Completely removed thread-local global decode state (`CURRENT_DOC_TEXT_CTX` / `DocTextDecodeGuard`). Every `CadDocument` and nested XREF carries its own immutable `Arc<DocDecodeCtx>` (`$DWGCODEPAGE` + auto-discovered drawing-directory `.shx` fonts without requiring `CADPEEK_SHX_DIR`), preserving mixed-codepage XREF decoding (`ANSI_936` host + `ANSI_1252` child) and full thread safety.
- **Upstream `acadrust-0.6.9` Native Protocol Integration (`lib.rs`, `ctb.rs`, `fidelity_ext.rs`)**:
  - Upgraded DWG loading to `DwgReadOptions::failsafe()` so third-party custom ObjectARX records degrade cleanly with explicit `degraded_reasons` instead of crashing the whole drawing.
  - Replaced hand-rolled CTB and AcGi proxy parsers with `acadrust::plot_style::PlotStyleTable` and `acadrust::entities::proxy_graphics::CheckedProxyGraphics`.
  - Added lossless MTEXT pre-normalization (fixing `\t` tab truncation, `\C1;2400` colored-number consumption, `\S+0.05;` single-sided stacks, `\O`/`\K`, and `\M+1..5` Shift-JIS/Big5/EUC-KR/GBK escapes), R2018+ multiline `ATTRIB.embedded_mtext` + `ACAD_FIELD` extraction, and EMF `ETO_GLYPH_INDEX` guard; removed blind `ACAD_TABLE` group-91 preflight rejection.
- **Full 3D `Aff(3)` Matrix Chain, Unified Natural $C^2$ Cubic Splines & Differential Geometry (`curves.rs`, `transform.rs`, `scene_ir.rs`)**:
  - Preserved full 3D `Mat4` chains through nested `INSERT` hierarchies with exact leaf-level conformality checks (requiring both equal column norms and orthogonality $ab + cd = 0$) and analytic conjugate-radius ellipse bounding boxes (eliminating 41.4% sheared-circle bloat across `query` and `render`).
  - Consolidated all 4 divergent spline samplers into a single `curves.rs` Cox–de Boor NURBS + AutoCAD chord-length Natural/Clamped/Periodic $C^2$ cubic fit-point spline evaluator.
  - Applied exact affine Jacobian area scaling $|\det A| \cdot A_0$ + 8-point Gauss–Legendre elliptical arc quadrature on non-uniformly scaled bulge polylines, curve-preserving open `LINE+ARC` planar half-edges, Eulerian bipartite planar dual-graph BFS for single/double-pinch kissing open-`LINE` holes, and opt-in `--gap-tol` endpoint/T-junction snapping.
- **Multimodal Visual Parity, Security Sandbox & Space Alignment (`scene_ir.rs`, `fidelity_ext.rs`, `lib.rs`, `topology.rs`)**:
  - Added `SortOrderIndex` draw-order `WIPEOUT` occlusion (`occluded_by_wipeout`, excluded by default and reversible via `--include-occluded`), exact `SPATIAL_FILTER` `ACAD_XREC_ROUNDTRIP` group-70 inversion parsing, non-transitive Overlay XREF handling (`depth > 0`), and default `XrefSandboxPolicy::SameDirOrSubdir` blocking parent/symlink traversal (override via `--allow-external-xrefs`).
  - Unified `$TILEMODE=0` PaperSpace viewport text projection (including viewports on turned-off border layers) for exact `inspect.texts_total == query(ANY_TEXT).total` parity, aligned `measure --norm` overview margins & `audit.health.layout` to Model space, enforced deterministic `SortOrderIndex` and layout ordering, and upgraded `diff` to translation-invariant R*-tree continuous Euclidean/$D_n$ tolerance + Tier-3 exploded `LINE` ↔ `LWPOLYLINE` segment-multiset equivalence (`representation_only_changes`).
- **Multi-Scale `scale_zones`, Dual-Tier `header_insunits_area_m2` & Scoped Unit-Note Voting (`lib.rs`, `scene_ir.rs`)**:
  - Replaced `p80` spread hiding with strict worst-case `max_rel_dev <= 5%`: multi-scale ModelSpace drawings refuse fabricated global `total_net_area_m2` (`area_m2_unavailable_reason = "multi_scale_modelspace"`) and emit partitioned `scale_zones`; unannotated drawings with valid `$INSUNITS` expose explicit unverified fallback `header_insunits_area_m2` + `area_m2_confidence`.
  - Replaced first-hit unit-note short-circuiting with whole-drawing clause-split scoped voting (`ElevationOnly` ignored without poisoning sibling clauses; `LocalScope` detail notes never hijack `GlobalScope` drawing units; conflicting global notes fail closed).
- **4-Corner PSLG Title Blocks, Multilingual DIN/JIS/KS, 3-Line Open Tables & Tri-Surface Schema Parity (`cad_protocol.rs`, `domains/titleblock.rs`, `cli_schema.rs`, `mcp_stdio.rs`, `cad_trace.rs`)**:
  - Generalized PSLG title-block detection to all 4 corners + perimeter strips, normalized spaced non-numeric scales (`见  图`, `示 意`, `N . T . S .`), added German DIN / Japanese JIS / Korean KS labels strictly inside `domains/titleblock.rs` (with `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`), added open 3-line borderless table (`三线表`) detection and 2-line heading-led MCAD technical notes.
  - Guaranteed canonical `entities` array across all `query --text` flag combinations, added Clap `CommandFactory` reflection parity tests for `schema --json` & live MCP `tools/list`, aligned `INVALID_*` exit code `2` / `PyValueError`, and added zero-overhead opt-in `CADPEEK_TRACE_JSONL` tracing + `scripts/eval/verify_split_disjoint.py` + `oracle_eval.py` `summary.json`.

### Breaking Semantic Upgrades (Agent Precision & Anti-Overfitting)
- **Dual BBox Contract (`sheet_bbox` vs `extents_bbox`)**: Split drawing extents into `sheet_bbox` (alias `bbox`, outlier-clipped for framing/rendering with `bbox_outliers_excluded` count) and `extents_bbox` (filters only non-finite / `>1e15` bad coordinates, satisfying `extents_bbox == union(query finite physical entities)`). Fixed partial `ELLIPSE` arc bboxes, degenerate zero-extent `HATCH` boundary paths, all 9 `DIMENSION` subtype defpoints + `*D` block geometry extents, and top-level uninstantiated `ATTDEF` exclusion.
- **Strictly-Nested Parity Net Area, Closed-Form Curve Geometry & Separate `hatch_area` (`total_net_area`, `total_gross_area`, `hatch_area`)**:
  - `total_gross_area` computes the NonZero union of all closed regions (explicit closed contours + 2-edge-connected planar faces of open linework after `O(V+E)` dangle & Tarjan bridge pruning).
  - `total_net_area` subtracts **strictly nested** inner regions by longest-path containment depth parity (plus each self-touching contour's own Even-Odd interior holes, e.g., keyhole polygons), while **partially overlapping** contours NEVER subtract each other.
  - Deduplication uses local-origin canonical vertex-sequence congruence (Booth's cyclic minimal rotation + reversal + `XXH3-128`), distinguishing non-congruent shapes sharing centroid/area/perimeter.
  - `hatch_area` reports visible `HATCH` area independently per each HATCH's protocol `HatchStyleType` (`Normal`/`Outer`/`Ignore`).
  - Analytic curves (`CIRCLE`, `ELLIPSE`, `ARC`, bulge polylines) preserve exact closed-form area (Green's Theorem), perimeter (exact arc length + Gauss-Kummer AGM elliptic integral), and analytic bbox extrema; all loop noding/snapping/overlay runs in space-local shifted coordinates using Shewchuk's exact `robust::orient2d` predicates and scale-relative tolerances (zero `r3()` truncation or absolute clamps), achieving full translation/rotation/scale invariance and `DWG == DXF` parity.
- **Dimensional-Homogeneity `m²` Chain (`calibrated_scale`, `scale_source`)**: Unified `m_per_cad` resolution across `measure`, `measure --loops`, and `audit` (`loops[].area_m2` and `total_net_area_m2` share one authoritative function by construction). Reads `ACAD/DSTYLE` XDATA (`DIMLFAC`, `DIMPOST`, `DIMLUNIT`) and header `$DIMPOST` directly instead of parsing "first positive number" from text; ambiguous unit-conversion `DIMLFAC` (`10^k`, `25.4^{±1}`, `304.8^{±1}`, `12^{±1}`) without protocol `DIMPOST` unit suffix (strictly after `<>`, rejecting prefix-only templates like `M<>`/`L=<>`) returns `null` with `area_m2_unavailable_reason = "dimlfac_scale_or_unit_ambiguous"`; unit-note text alone cannot decide and only corroborates (`confidence = "high"`) or vetoes (`dimpost_conflicts_with_unit_note` / `dimpost_conflicts_with_insunits`); non-conversion `DIMLFAC` (e.g., `0.2` enlarged detail) scales locally. Fixed double `.to_degrees()` on angular dimensions (`Angular2Ln`/`Angular3Pt`) and guaranteed `inspect.dims[].shown == query DIMENSION.text`.
- **Unbounded R-Tree Loop Noding, Honest Degradation & Non-Plotting Layer Rule (`scene_ir.rs`, `lib.rs`, `topology.rs`)**:
  - Removed hardcoded `60,000`-segment noding/snapping cliffs and fixed scale-invariant arc/spline tessellation (`PI/32` dimensionless steps + SE(2)-invariant arc-length RDP) + CCW winding normalization before `NonZero` overlay (`union(loops) == total_gross_area`, `rot30` drift `<= 1e-6`, recovering >98.8% of `canteen.dwg` rooms in ~3.8s).
  - Replaced silent partial fallback on budget exhaustion with explicit wall-clock budget (`CADPEEK_NODING_BUDGET_MS`) returning `null` areas + `*_lower_bound` + `degraded: true` + `loops_incomplete: true`, strictly separating `truncated` (pagination `returned < total`) from `loops_incomplete`.
  - Excluded non-plotting layers (`Defpoints` and `Layer.plot = false`) by default in T5 area/loop extraction, surfacing excluded geometry transparently via `excluded_nonplot_layers: [{layer, entities, length}]` with opt-in `--include-nonplot-layers`. Fixed `SPATIAL_FILTER` (XCLIP) `inverse_block_transform * clip_bound_transform` so clipped nested block geometry (e.g. `sample_AC1015` `my_block` circle) is preserved accurately.
- **Space-Aware Units, `measure` Default Model & Three-Part PaperSpace Viewport Breakdown (`scene_ir.rs`, `lib.rs`)**:
  - `measure` (and `audit`) default to `Model` space (`layout_selection_reason = "measure_defaults_to_model_space"` + `active_layout_per_tilemode`), while `inspect`, `render`, and `query` honor `$TILEMODE`.
  - PaperSpace derives its own units from `PlotSettings.paper_units` / `$MEASUREMENT` (`units_source = "plot_settings"`), never inheriting ModelSpace `$INSUNITS`.
  - Explicit `--layout <PaperSpace>` returns strictly separated `paper`, `viewports[]` (with `scale_ratio`, `lambda`, `twist_deg`, `clip_model_polygon`, `model`, `paper_projected_*_area`, `frozen_layers_in_vp`, and non-plan/perspective degradation), and `model_visible_union` (boolean union across viewports with zero double-counting even under heterogeneous `VPLAYER` freezes), never summing paper-unit and model-unit areas.
- **`$DWGCODEPAGE` `%%nnn` Decoding, Zero C1 Control Characters & Glyph-First SHX Rebar Classifier (`lib.rs`, `shx_font.rs`, `domains/aec.rs`)**:
  - Decodes `%%128..=%%255` through `$DWGCODEPAGE` (`encoding_rs`, default `WINDOWS_1252`: `%%131 -> 'ƒ'`, `%%132 -> '„'`, `%%233 -> 'é'`; multi-byte codepages like `ANSI_936` preserve literal `%%nnn` with `undecodable_percent_codes`) and strips all C1 control characters (`U+0080..=U+009F`) globally.
  - Classifies rebar SHX fonts primarily by parsing vector glyph geometry (`130..=134`) from available `.shx` files (overriding filename), falling back only to a narrowed whitelist (`tssd*`, `sjqy*`, `fsdb*`, `*rebar*`, `*钢筋*`, removing general `gbenor`/`gbcbig`/`hztxt`) flagged via `rebar_font_inferred_by_name: true`.
- **Build-ID Consistency Gate (`build.rs`, `--version --json`, `_rust_core.build_id()`)**: Embeds `git HEAD` + Rust source tree SHA-256 into both the standalone CLI and PyO3 extension, enforced in CI (`cargo build` -> `maturin develop` -> `pytest`) via `tests/test_build_consistency.py`.
- **Protocol-First Layout, MTEXT, Constant ATTDEF & Font-Scoped Rebar Decoding**:
  - Active layout resolution honors CAD protocol `$TILEMODE` (`doc.header.show_model_space`) and `*Paper_Space` directly (eliminating aspect-ratio override on `$TILEMODE=1`) and reports `layout_selection_reason` on `inspect`. PaperSpace `inspect` projects active `VIEWPORT` annotations (respecting `ViewportStatusFlags::is_off` `0x20000` and `dxf_status != 0`) for exact `inspect` vs `query` parity.
  - Replaced hand-rolled MTEXT stripping with `acadrust::entities::mtext_format::parse_mtext` (preserving `\N` column breaks and `\X` dim-line breaks).
  - Constant non-invisible `ATTDEF` inside blocks (`flags.constant && !flags.invisible`) is now emitted once per `INSERT` across `inspect`, `query`, and `RichSceneIR`.
  - Core text decoder strictly decodes `%%nnn` as character codepoint `nnn`; Chinese structural rebar SHX mapping (`%%130..134`) moved to `domains/aec.rs` and activates ONLY for rebar SHX fonts.
  - Moved bilingual title-block keyword lexicons out of core `cad_protocol.rs` into `domains/titleblock.rs` (with `MAIYULAO_NO_TITLEBLOCK_LEXICON=1` ablation toggle) and added lexicon-free topological label-to-right-cell pairing.
- **Entity Count Semantics (`visible_entities` & `total_visible_entities`)**: `inspect.visible_entities` counts top-level visible entities in the active layout, while `measure.total_visible_entities` counts expanded visible physical entities across `INSERT`/`MINSERT` trees and active `VIEWPORT`s in the normalized scene IR.
- **Structural Title Candidate & Field Validators (`drawing_title_candidate`, `fields_rejected`)**: Kept `title_block.drawing_title` strictly zero-guess while adding `drawing_title_candidate: {text, cell, score, reasons}` ranked by orientation-agnostic CAD text-height rank, physical cell area share, and merge topology (zero vertical row-index bias; supports horizontal ISO/AIA blocks & short English titles like `"ROOF"`/`"SITE"`, with read-only exact-match bilingual ZH+EN exclusions in `domains/titleblock.rs`). Added strict format validators for `drawing_no` (rejecting strict calendar dates), `scale` (exact non-numeric token match + numeric ratio, including optional `"比例"`/`"SCALE"` prefix), and `date` (CJK, ISO/numeric, English month abbreviations, and 2-digit-year dates); rejected values are preserved transparently in `title_block.fields_rejected`.
- **Standalone Binary Optimization & CAS Hashing**: Switched release profile to `opt-level = "s"` + `lto = "thin"` + `strip = "symbols"` keeping the standalone binary at ~21 MB (`< 25 MB` gate with zero feature drops); upgraded Level-2 full-file CAS cache verification to `xxhash-rust` (`XXH3-128`).
- **Authoritative Linetype & PDF Solid-Line Preservation**: Unified all 4 rendering backends (`pdf_export`, `render`, `svg_labels`, `tiles`) onto `resolve_linetype_dash`: table-defined `LTYPE` records with empty or all-non-negative elements strictly remain solid (never falling through to name heuristics), unresolved external linetypes default to Continuous/solid per AutoCAD spec, true physical dash/gap scales are preserved without inflating sub-pixel or shrinking large-period patterns, and `INSERT` / `$PSLTSCALE` linetype scaling follows AutoCAD rules.
- **Physical Text Separation & Instance Disambiguation**: Separated physical sheet texts (`inspect.texts`, `texts_total`, `query --type ANY_TEXT`) from synthetic `STITCHED_TOKEN` (`stitched_tokens_total`, `--type STITCHED_TOKEN`) and template `ATTDEF` (`--type ATTDEF`). Added `insert_handle_path` and `sub_id` on `query` entities to disambiguate repeated `INSERT` instances, and converted all serialized `HashMap`s to `BTreeMap` for 100% cross-thread byte-identical determinism.

### Reliability, Generalization & Agent Actionability
- **Hostile-Input & Resource Guards**: Added pre-flight block-expansion budget (`DEFAULT_MAX_EXPANDED_ENTITIES = 2_000_000`, `MAIYULAO_CAD_MAX_EXPANDED`, `RESOURCE_LIMIT`), ASCII DXF count/OLE/negative-LTYPE-73 pre-flight guards, `UPSTREAM_PANIC` error class, `cycle_refs_count`, `invalid_entities`, exact `f64` Liang–Barsky / Sutherland–Hodgman clipping for long lines in JPG/PDF/SVG/tiles, and `missing_glyphs` reporting (plus opt-in `embedded-cjk-font` feature requiring an explicit OFL font `<= 5 MiB`).
- **Format-Agnostic, Scale-Relative & Rotation-Normalized Layout Analysis**: Normalized binary DWG MTEXT soft wraps (`\r\n`) and degenerate HATCH loops so DWG == DXF; replaced remaining absolute coordinate floors with median-text-height / sheet-diagonal ratios; added dominant text-orientation normalization (`detect_dominant_text_angle_rad`) so 30°/90° rotated drawings preserve `title_block`, `design_notes`, `grid_tables`, `callout_clusters`, `frames`, and `sub_views` even with `--no-rotate`.
- **Agent Actionability & Deprecation Window**:
  - Added `degraded: bool`, `degraded_reasons: [...]`, `other_layouts: [{name, entities, texts, hint}]`, and `--budget-tokens N` (progressive context pruning preserving `title_block`, bboxes, `degraded_reasons`, `calibrated_scale`, `other_layouts`, with `budget_pruned` + lossless `retrieval_hints`).
  - **Deprecated (retained through `v11.2.x` for migration)**: `needs_oda_fallback` and `oda_fallback_reason` remain populated alongside `degraded` / `degraded_reasons`. Downstream agents should migrate to checking `degraded` and branching on `degraded_reasons`.

## [10.0.1] - 2026-12-10

### Kernel Primitives & Agent Pagination Fixes
- **Region `--bbox` Polygon Containment (`scene_ir.rs`)**: Switched `compute_closed_loops_with_gap_tol` and `extract_closed_loops_in_scene` `--bbox` filtering from bbox-intersection to strict containment (`bbox_contained_in`) so enclosing outer frames (e.g., A3 sheet borders) never pollute local sub-region net areas in `measure`, `measure --loops`, or `audit`.
- **Composable `query --text` Filters (`lib.rs`, `cadpeek_rs.rs`, `mcp_stdio.rs`)**: Added `search_inspect_output_filtered_paged` and `search_file_rs_filtered_paged` so CLI `query --text` and MCP `cad_query(text=...)` respect simultaneous `--bbox`, `--norm`, `--layer`, and `--type` filters (including `--layout all` and `--with-axes`).
- **Lossless `inspect` / `query --offset` Ordering & `ANY_TEXT` Alias (`lib.rs`, `scene_ir.rs`)**: Unified `(y desc, x asc, handle)` deterministic spatial ordering across `inspect.texts` and `query --type ANY_TEXT --offset`, and added the `ANY_TEXT` wildcard matching `TEXT | MTEXT | ATTRIB | ATTDEF | STITCHED_TOKEN | TOLERANCE | MULTILEADER | VERTICAL_LABEL | CALLOUT_CLUSTER | DESIGN_NOTE`.
- **MCP `cad_measure` Pagination & Docs Sync (`mcp_stdio.rs`, `cli_schema.rs`, `README.md`, `README_ZH.md`, `AGENTS.md`)**: Exposed `offset` pagination on MCP `cad_measure`/`cad_stats` (`instances=true`) and CLI `measure --offset`, added public MIT-clean `AGENTS.md`, and synchronized README docs to `v10.0.x` pure-Rust 7-primitive interfaces.

## [9.0.0] - 2026-12-09

### Major Architecture & Fidelity (`M1` + `M2`)
- **Unified `RichSceneIR` Frontend**: Consolidated all four visual/export backends (`render.rs`, `pdf_export.rs`, `svg_labels.rs`, `tiles.rs`) onto a single `RichSceneIR` primitive stream, deleting **9,447+ lines** of duplicated entity traversal code.
- **Engineering Fidelity Upgrades**: Added `SORTENTSTABLE` (`DRAWORDER`) draw order, complex text/shape linetypes (`GAS_LINE`/`BATTING`/SHX shapes), `RasterImage` polygonal clipping & embedding, non-rectangular PaperSpace `VPCLIP`, block-less `DIMENSION` & ACIS `3DSOLID`/`REGION` `explode()` wireframe projection, built-in royalty-free single-line `.shx` fallback fonts, and **PDF 1.5 Optional Content Groups (`/OCProperties` + `/Type /OCG` toggleable CAD layers)**.
- **Agent-Native 7 Orthogonal Core Primitives**: Converged the primary CLI & default MCP surface from 19 → 7 orthogonal verbs (`inspect`, `query`, `measure`, `render`, `audit`, `diff`, `annotate`) with 100% backward-compatible hidden aliases, unified 5-piece spatial filters, and dynamic MCP `protocolVersion` negotiation (`2024-*` / `2025-*` / `2026-*`).

### Takeoff, Georeferencing & Native DWG Output (`M3`)
- **Exploded-Symbol Matching (`query --like-bbox`)**: Rotation-, mirror-, and scale-invariant geometric template matcher over `RichSceneIR`.
- **RANSAC Auto-Align Diff (`diff --auto-align`)**: 2D similarity RANSAC + Umeyama refinement eliminates false positives on shifted/rotated/rescaled revisions.
- **GCP Satellite Overlay & GeoJSON (`render --tiles --gcp` / `--format geojson`)**: 4-parameter Helmert least-squares georeferencing onto Leaflet satellite basemaps plus RFC 7946 `features.geojson` export.
- **Native Binary `.dwg` Write & Multi-Frame Physical Split**: `annotate -o reviewed.dwg` and `frames --export-cad-dir ./sheets --cad-format dwg|dxf`.

### Pluggable Vertical Domain Packs (`M4`)
- **AEC (`domains/aec.rs`)**: Structural `AxisGrid` extraction & `--with-axes` coordinate tagging across `query`/`diff`/`audit`, Door/Window/Equipment `cross-check` reconciliation, and multi-discipline `overlay-check` clash detection (`--profile aec`).
- **TianZheng Fallback (`domains/tarch.rs`)**: Deterministic DXF group-code decoding for `PROXYGRAPHICS=0` `TCH_AXIS`/`TCH_WALL`/`TCH_OPENING`/`TCH_COLUMN`/`TCH_ELEVATION` injected directly into `RichSceneIR` rendering.
- **MCAD PMI (`domains/mcad.rs`)**: Native `TOLERANCE` GD&T feature control frames with leader binding, exact GB/T 1800 / ISO 286-1 tolerance zone & fit solver, threads, chamfers, and surface roughness (`--profile mcad`).

### Real-World Corpus Fidelity & Kernel Hardening (`v9.0.0` Pre-Release)
- **Generic Stacked / Leader Callout Clustering (`inspect.callout_clusters` + `query --text`)**: Pure geometric spatial clustering (zero domain regex) merges vertically stacked annotations and leader-bar pairs (including cross-layer `TEXT` + `TEXT` and left/right-pointing `MULTILEADER` + `TEXT`) while excluding tables, title blocks, design notes, and long legends.
- **AutoCAD `.ctb` Protocol Fix (`ctb.rs`)**: Fixed `0xC3000000` pure-black decoding, out-of-order `plot_style` `Color_<N>` slot mapping, keyed `custom_lineweight_table`, and `screen=` parsing.
- **Visual Parity & Mechanical PMI**: Added `OLE2FRAME` table fallback rendering, `MTEXT` inline `\H` height scaling & `rectangle_width` word-wrapping, PaperSpace `VIEWPORT` projection across turned-off border layers, pure-vector rendering for all 14 ASME Y14.5 / ISO 1101 GD&T symbols (eliminating missing-font tofu boxes), `\S` stacked-tolerance digit spacing, and recursive `INSERT`/`ATTRIB` traversal in `domains/mcad.rs`.
- **AEC & TArch Robustness**: Filtered non-axis layers (`DOOR`/`WINDOW`/`FURN`) from structural axis detection, added English `DOOR SCHEDULE`/`WINDOW SCHEDULE` (`SYM.`/`REF#`) matching, and disabled unaligned binary blind scans on `AC1032` `PROXYGRAPHICS=0` entities.
- **Native `.dwg` Sanitization, MCAD Boundaries, Auto-Layout, Title Block & Unit Warnings**: Stripped non-encodable custom/unknown objects (e.g., `DATATABLE`) before `DwgWriter` and turned `--export-cad-dir` all-frame write failures into explicit errors; fixed `domains/mcad.rs` non-consuming delimiter boundaries (`Ra1.6/Ra3.2`, `M8,M10`, `C1.5/C2`) and rejected steel/concrete grades (`C30`/`C45`) as chamfers; upgraded `--layout auto` to prefer plotted PaperSpace viewport sheets when ModelSpace is an unframed extreme-aspect-ratio draft (`>3.5`); filtered GB/T 10609.1 boilerplate (`共 张 第 张`, `（签名）`, `见 图`) from `title_block.drawing_title`; and added `unit_mismatch_warning` across `inspect` / `measure` / `audit` when design-note units (`cm`/`m`) conflict with `$INSUNITS`.

## [8.0.2] - 2026-12-09

### Release & Installer Closed-Loop Fixes
- **Version Bump to `8.0.2`**: Updated `rust/cadpeek_rs/Cargo.toml`, `pyproject.toml`, `package.json`, `src/cadpeek/__init__.py`, `.claude-plugin/plugin.json`, and `.claude-plugin/marketplace.json` (`Formula/maiyulao-cad.rb` intentionally stays on published `v8.0.1` hashes until `v8.0.2` release artifacts are generated).
- **`install.sh` & `install.ps1` `GH_PROXY` + SHA-256 Closed-Loop**:
  - Embedded `BUILTIN_SHA256` lookup tables covering all 6 published `v8.0.1` release binaries so mirror downloads still verify against pinned official hashes.
  - Prioritized checksum resolution: (1) built-in `BUILTIN_SHA256` entry, (2) direct official GitHub `SHA256SUMS.txt` with short timeout (`8s` connect / `20s` max), (3) explicit user-trusted `GH_PROXY` fallback for `SHA256SUMS.txt` with clear notice (never falling back to unconfigured public mirrors for checksums; remains Fail-Closed otherwise).
- **`npm/scripts/postinstall.js` Verification Hardening**:
  - Preserved real published `BUILTIN_SHA256["8.0.1"]` checksums (without mislabeling them as `8.0.2`).
  - Checks `BUILTIN_SHA256` first, then direct official `SHA256SUMS.txt` (`20s` timeout), then user-specified `GH_PROXY` only when direct fetch fails and `GH_PROXY` is explicitly configured; remains Fail-Closed when no trusted checksum can be resolved.

### QA Remediation & Security Hardening
- **Coordinate & Viewport Geometry (`BUG-01`–`BUG-04`)**: Fixed CLI/MCP `--norm` top-left Y-axis inversion with `[0, 1]` bounds validation, unified `$UCSXDIR` `auto_rotate` across Scene-IR & `annotate`, added PaperSpace viewport scale/clipping & viewport space isolation in `loops`, and fixed Scene-IR `normal.z=-1` `ELLIPSE` WCS center.
- **Security & Resource Caps (`SEC-01`–`SEC-03`)**: Added `XrefSandboxPolicy` (`CADPEEK_XREF_SANDBOX`) and server upload/CTB validation, escaped `</script>` and HTML title in tile `index.html`, and capped MCP `Content-Length` (32 MB), CTB zlib decompression (16 MB), and CFB stream allocations (16 MB).
- **Architecture & Stability (`ARCH-01`, `BUG-05`–`BUG-09`)**: Unified Scene-IR onto `CORE_DOC_CACHE` and `FONT_CACHE`, preserved `_rust_core` results when optional `ezdxf`/ODA are absent, replaced `.round()` bucket snapping with R*-tree + Union-Find clustering, fixed `ACAD_TABLE` 2D merged cell fills, CSV UTF-8-SIG BOM, and killable server timeout workers.

## [8.0.1] — Memory & Allocator Optimization (-64% Peak RSS)

- **CLI `mimalloc` Global Allocator**: Enabled `mimalloc` (`default-features = false`) on Linux/macOS/Windows standalone CLI binaries (Android keeps native Bionic Scudo; PyO3 `cdylib` stays on system allocator for ABI safety), reported in `maiyulao-cad doctor --json` (`"allocator": "mimalloc"`).
- **Memory-Budgeted LRU Caches**: Added byte budgets to `CORE_DOC_CACHE` (`192 MB`, `CADPEEK_DOC_CACHE_MB`) and `SCENE_CACHE` (`128 MB`, `CADPEEK_SCENE_CACHE_MB`) with out-of-lock drop + `malloc_trim(0)` on large evictions.
- **Streaming Zero-Cache `batch` + Mega-File Queue**: `batch` now parses without polluting `CORE_DOC_CACHE` and serializes `>= 10 MB` mega-drawings while keeping `< 10 MB` drawings parallel on `rayon` (cutting multi-mega-DWG peak RSS by **64.1%**, from 3.51 GB to 1.26 GB).
- **Repo Hygiene**: Rewrote `Dockerfile` to an ~80 MB pure-Rust multi-stage image, updated `Formula/maiyulao-cad.rb`, removed legacy ODA scripts/roadmaps, and fixed zero-ODA CI mocking.

## [8.0.0] — Clean Scene-IR Architecture & Full Hardening

### Architecture & New Universal AI Primitives
- **Clean `scene_ir.rs` Single-Source-of-Truth Layer**: 8-slot LRU cache, O(N) `XClipIndex` (eliminating O(N_objects × N_inserts) scans), case-insensitive layers & `VPFROZEN`, `0`-layer inheritance from parent `INSERT`, `$INSUNITS` resolver, and `rstar::RTree` spatial index.
- **3 New Zero-Domain-Coupling AI Primitives** (CLI + 15-tool Pure-Rust MCP + Python SDK):
  - `maiyulao-cad query`: R*-tree spatial & layer/type/block entity query returning `handle`, exact `bbox`, and optional stroked vertices.
  - `maiyulao-cad stats --instances`: Full per-`INSERT` & expanded `MINSERT` coordinates, rotation, scale, layer, and `ATTRIB` metadata.
  - `maiyulao-cad loops`: Layer-filtered closed polygon extraction (`i_overlay` net union area, `$INSUNITS`-derived `area_m2`, vertex rings, and point-in-polygon `contained_texts`).
- **15-Tool Pure-Rust MCP Parity**: Added `cad_query`, `cad_stats`, `cad_loops`, `cad_svg`, `cad_pdf`, `cad_annotate`; dual stdin/stdout framing (NDJSON + `Content-Length:` LSP headers).

### Reliability, Geometry & Contract Hardening
- **Zero Non-Test `.unwrap()` / `.expect()`**: Eliminated all 39 non-test panic sites across the Rust engine; hardened `.xlsx` sparse parsing (`MAX_XLSX_ROWS=5000, MAX_XLSX_COLS=200`), `parse_cell_ref` checked arithmetic, and ZIP local header bounds checks.
- **Geometry Truth**: Fixed mirrored `Arc` bbox double-negation, mirrored `LwPolyline`/`Polyline2D` `bulge` inversion, rotated `INSERT` text angle, `XCLIP` clipping across renderers/labels/tiles, associative `"L=<>mm"` / `"Ø<>"` substitution, and hybrid ModelSpace + PaperSpace extraction.
- **Zero Silent Truncation**: Explicit `total` / `returned` / `truncated` metadata across `inspect`, `search`, `query`, `stats --instances`, `loops`, `frames`, `audit`, `diff`; removed the 100-row table silent drop and standalone sparse-sheet table false discard.
- **De-Domainized `health` & Hardened `annotate`**: Removed subjective title-block/design-notes score deductions; pinned revision clouds on exact defect coordinates while staggering only leader text endpoints; auto-upgrade pre-R2007 DXF to UTF-8 `AC1027` and route annotations into the active PaperSpace/ModelSpace layout.
- **Python / Rust Unification & Installers**: Routed Python SDK unconditionally through `_rust_core`, unified `--norm` to `[0..1]`, moved `ezdxf`/`pymupdf`/`shapely` to optional `[legacy]`, fixed `\U+D800` surrogate, `\\M+5`, ACI `0` ByBlock, O(N) text dedup, 64-char SHA-256, and upgraded `install.ps1` / `install.sh` / `npm` postinstall to auto-resolve latest releases with `gh-proxy` fallback and `SHA256SUMS.txt` verification.

## [7.1.0] — Embedded MCP, Plugin, SVG, Grounded Labels, Health & Annotate
- Pure-Rust JSON-RPC 2.0 `stdio` MCP server (`maiyulao-cad mcp`), `.claude-plugin` marketplace manifest, `crop --labels-json` pixel-exact `fontdue` bounding boxes, layer-grouped vector `svg`, `health` scoring, and non-destructive `annotate` DXF writer.

## [7.0.0 – 7.0.2] — Tile Pyramid, Multi-Frame Batch, SHX, Advanced Tables & Agent-Native CLI
- Pure-Rust GIS tile pyramid (`tile` + `AcDbGeoData` + Leaflet preview + per-tile label index), `frames` / `--split-frames` / `batch` / `catalog-search`, recursive XREF & 3D mesh/AcGi proxy decoding, native `.shx` / BigFont bytecode decoder, diagonal headers / stitched long tables / OLE Excel extraction, compact `inspect --json`, `schema` introspection, and `skills/maiyulao-cad/SKILL.md`.

## [6.0.0 – 6.3.6] — Pure-Rust Native Engine
- Replaced the ~487 MB legacy ODA + Qt + Python stack with a standalone pure-Rust native engine (`acadrust` + `tiny-skia` + `fontdue` + `krilla` + `rstar` + `i_overlay`) supporting Windows, macOS, Linux, and Android.
