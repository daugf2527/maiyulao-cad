# 几何回归记录

2026-12-12，基线为 1772e16。使用 debug CLI 运行合成 DXF 的 10 个黑盒断言，数值相对容差为 1e-6，绝对容差为 1e-8。基线只通过 G00 整圆面积。额外压力样本中，250×250 矩形内 64 个半径 10 的分离圆孔净面积正确，增加为 65 个时多算 32.78705983。

## G10 单位和开口

统一图头单位、文字缩放、图纸空间和规则包换算。单位 14 对应 0.1 米，未知单位不再产生虚构的毫米冲突比。样条按源标志判闭合，圆弧保留可表示的非零角跨度，椭圆接近整圈时保留实际缺口。

阶段构建 b3249f9917ff259b 通过 3/10。G06 的米、毫米及近整圈椭圆均为开放，闭合面积为 0。G07 的大半径短弧长为 87.26646259971648。未覆盖非标准外部 CAD 写入的异常参数。

## G11 三维基轴

圆、圆弧、椭圆由 cad-kernel 统一映射为参数轴。椭圆在世界坐标取法向与长轴叉积，圆和圆弧先转换对象坐标系。场景保留轴用于量算，外框取局部驻点和端点。绘制和比对复用同一椭圆投影。

阶段构建 88d16952b50e823c 通过 4/10。G04 的倾斜椭圆在 query 返回 y 范围 ±30，measure、loops、audit 面积均为 9424.77796077。圆的版本比对待 G13 单独验收。

## G12 样条

cad-kernel 直接使用已锁定的 kurbo 0.13.1。acadrust 的分段 NURBS 接口为私有，公开的 flatten 采用等参数采样。因此保留 de Boor 的齐次求值，将每个非空节点区间转为 Bézier 段。二维一次至三次多项式交给 kurbo 的 ParamCurveArclen 求长、ParamCurveExtrema 求极值、flatten 生成轮廓。投影和实例放置先于求长。DWG 的无权三次周期样条调用 acadrust 的 periodic_to_clamped_cubic。正权有理段、高次段和非平面段通过弦长与控制多边形长度差控制细分。拟合点支持弦长、向心和等距参数及端点切线。

单实体上限为 131,072 点、16 次、24 层递归、1,600 万估算步。无效节点、无效权重、无法还原的自定义参数或超预算会使场景查询和量算降级，记录 spline_* 原因。完整重节点分开生成子实体，避免把断点间空白算作线长。只接受一条连续折线的旧接口遇到多段会返回空数组，渲染链对断点的处理仍需后续核验。曲线轮廓细分目前按局部比例计算，尚未按不同输出设备的像素误差独立选取。

阶段构建 cd562a89d81ef258 通过 8/10。G01 在 RAYON_NUM_THREADS 设为 1、4、16 时均得长度 118.057983299、峰高 50。cad-kernel 的 6 个样条测试均通过，覆盖相邻可表示浮点节点、同形重参数、断点、周期、切线、加权四分之一圆、异常数据和点数上限。G02、G03、G05 已通过，G08 仍为 0，G09 仍为 50481.1205376。

实图库补测覆盖跨行业 1,050 份和国内开发集 572 份，其中空文件 1 份。首次扫描有 8 份触发递归限制，另 1 份含 21,540 个控制点的长曲线触发点数上限。为尖点加入随层深均分的误差额度及浮点分辨率下限，为长控制网加入整体尺度的轮廓误差下限，保留每段极值与独立求长。调整点数上限后，构建 29782366d5565057 在 568 份有样条的图纸中逐条求值 131,050 次，无求值失败，最大递归深度 18。该探针只检查文档中的原始样条投影，未验收每个实例和布局的精度。G00–G09 再次通过。

## G13 版本比对

顶层样条先以外框筛选，再比较各段的 Bézier 控制点及归一化权重，允许反向遍历和各段节点区间的线性重参数。圆、圆弧和椭圆使用统一投影，比较中心、不同方向上的投影半径及局部弧的角跨度与端点。无法确定的顶层曲线分别计入 unresolved_a、unresolved_b 和对应总数，输出 curve_geometry_unresolved。既有 R 树筛查、稳定次键和折线拆分合并对照继续保留。

阶段构建 333bf6ed26f3b0ba 通过 G00–G09，T6 的精确率与召回率均为 1，负对照误报数为 0。topology 的 18 个单元测试通过。手工破坏节点顺序时，diff 的左图总数为 1、未决为 1，measure 标记 spline_invalid_knots，净面积为 null。不同次数或不同段数的等价样条尚未归一化，嵌套块与填充内的曲线仍经原有内容摘要比对。

## G14 局部裁剪与布尔面积

圆、圆弧和椭圆以投影基轴解矩形边界交点，用区间中点筛选并分别积分。一般折线沿用 i_overlay 的裁剪。嵌套轮廓先判深度，再对同层外框分组。孤立轮廓使用解析面积，多个轮廓的外框相交时，按内接多边形的面积误差上界选择圆或椭圆的细分数，再用 i_overlay 的局部坐标 i64 路径合并。同层同组细分预算为 1,048,576 个圆锥曲线顶点，超出时跳过该连通分量，返回不完整原因 conic_overlay_point_budget 和其余分量的下界。视口裁剪生成的新轮廓清除原曲线基轴。

阶段构建 3657083b8e45563a 通过 G00–G09 全部十项。G08 从 0 恢复到 0.200240566922。G09 为 50548.1393324。额外 DXF 中，64、65、81 个分离圆孔在 1、4、16 线程下分别返回 42393.807017、42079.6477517、37053.0995059，与解析值的最大绝对误差为 3.37e-8。cad-kernel 13 项测试通过，主包新增的两项测试覆盖双孔嵌岛、64/65 孔、大坐标相切和重叠。

误差预算针对同层圆锥曲线的并集。高偏心率椭圆的弧长使用数值积分，跨层嵌套、含 bulge 的多段线、非矩形视口剪裁仍依赖轮廓近似，尚未证明其统一误差上界。

T5 的 quick 模式通过 5/5 解析算例，最大相对误差 3.12e-12。公开图纸的 measure、loops、audit 三条链 15/15 一致。本次 quick 跳过独立真值核对。

## 阶段四 · 几何精度边界、闭环透传、样条断点渲染与分页版本检测（2026-12-12）

### 1. 已知慢图（5 视口 8 曲面）`loops_incomplete` 根因与两项修复

- **根因诊断**：该 5.62 MiB 样本在 `Model` 展开 8 个 3D ACIS 曲面后产生 71,380 条高重叠 2D 线框段（`Layout1` 5 视口合计 88,021 段），二维平面交点切分触发上限 `max_total_splits = 1,500,000` 并诚实降级为 `loop_noding_budget_exceeded` 与 `loop_cycle_step_limit_reached`（不伪造完整净面积，仅给出安全下界）。
- **修复 1（确定性）**：`scene_ir.rs` 原降级消息读取并行 `atomic_splits.load()`，导致同图两次运行交替输出 `splits=1503467` 与 `splits=1503921`。现改为确定性输出 `split_limit={max_total_splits}`，同图连续运行 `degraded_reasons` 逐字节一致。
- **修复 2（`Layout1` 降级透传）**：原 `PaperSpaceMeasureBreakdown` 未将各视口及 `model_visible_union` 的 `loops_incomplete` / `degraded_reasons` 聚合回顶层，导致 `Layout1` 误报 `loops_incomplete=false, degraded=false`。现已完整透传，复测 `Layout1` 诚实报告 `loops_incomplete=true, degraded=true, reasons=["non_plan_viewport", "loop_noding_budget_exceeded(n_segments=88021, split_limit=1500000)", "loop_cycle_step_limit_reached"]`。

### 2. 样条断点渲染、曲线边界解析真值与 DXF 预检误杀修复

- **样条断点渲染修复**：旧渲染路径 `rich_ir/normalize.rs`（`EntityType::Spline`、`EntityType::Helix`）与 `rich_ir/explode_bridge.rs` 调用 `eval_spline_2d/3d`，在完整重节点（multiplicity = degree + 1）处返回空点集，导致整条样条从 PNG/PDF 渲染中凭空消失。现统一改为调用 `crate::curves::trace_spline` 分支逐段输出，既完整绘制全部连续分支，又绝不在断点间隙绘制虚假桥接线。
- **DXF `ACDBASSOC*` 预检误杀修复**：AutoCAD 导出的真实 DXF 中 `ACDBASSOCPERSSUBENTMANAGER` 用 group 90 = `1000000000` 表示持久子实体基址，`ACDBASSOC*DEPENDENCY` 用 group 90 = `2147483647`（`i32::MAX`）表示默认 `order` 哨兵（与 `acadrust-0.6.9` `associative.rs` 源码核实一致，且上游已对真正计数做 `min(100_000)` 封顶）。`doc_loader.rs::check_dxf_preflight_limits` 现精准豁免这两类合法哨兵，同时保留对 `ACDBASSOCNETWORK` 等恶意计数炸弹（如 `500_000_000`）的 `ResourceLimitExceeded` 拦截；原被误杀的真实 DXF 样本复测 `inspect`/`measure` 恢复正常通过。
- **新增解析真值回归**（[tests/test_geometry_and_pagination_phase4.py](../../tests/test_geometry_and_pagination_phase4.py)，6/6 通过）：
  1. 断点样条：解析长度 `102.0`（相对误差 `< 1e-6`），PNG 像素采样证实左右两支均绘制且中段间隙 0 像素桥接，矢量 PDF 正常输出 `4` 图元。
  2. 跨层 4 级嵌套曲线孔岛（同心圆 R=100/60/30/10 交替落于两层）：`measure`/`loops`/`audit` 三入口净面积与 `π(100² - 60² + 30² - 10²) = 7200π` 一致。
  3. 镜像 + 非均匀缩放弯曲块 `INSERT`（`sx=-2, sy=3`）：验证面积按雅可比 `|det| = 6` 守恒且弧长符合椭圆积分真值。
  4. 非矩形凹 L 形视口裁剪：验证裁剪后净面积精确等于 L 形区域 `300.0`（剔除凹口 `100.0`）。
  5. 注：本地 `.venv` 暂未安装 `shapely`，故 T5 完整模式的第三方 Shapely 实图面积对照暂记为环境缺失待补；T5 quick 模式解析真值 5/5（最大相对误差 `3.12e-12`）+ 公开 15 图三入口守恒 15/15 全部通过。

### 3. 文字分页版本变更检测与 `BOTTOM_LEFT` 锚点一致性修复

- **翻页版本检测（`snapshot_version`）**：`cache_version.rs` 新增 `verify_file_snapshot_version`，所有单文件 `query` JSON 响应附带 `<32-hex-xxh3>-<bytes>` 内容指纹 `snapshot_version`，CLI `--snapshot-version` 与 MCP `snapshot_version`（同步注册于 `command_spec.rs`）在查询前后双重校验；即使翻页中途对文件做**等长原地改写并恢复原 `mtime`**，CLI 仍立即返回 `INPUT_CHANGED`、MCP 返回 `isError + InputChanged`。
- **`BOTTOM_LEFT` 锚点漂移修复**：在 24 张分层真实图纸对拍中发现 `scene_ir.rs::visit_text` 对 `Left + Bottom` 文本手写了与 `text_decode.rs::text_anchor_ocs` 相反的对齐点选择分支，导致 1 张跨行业图排序出现分歧（23/24）。现 `visit_text` 统一复用 `crate::text_anchor_ocs`（并升级为完整 3D `ocs_to_wcs_xy`），消除重复逻辑并新增单元测试 `test_bottom_left_text_anchor_inspect_and_query_order_parity`。
- **同版本复测**：公开 15 图门禁 **15/15（20/20 用例）通过**；两库按尺寸分箱中位抽样 **24 张真实图纸（12 跨行业 + 12 国内设计院，20 张触发多页翻页，合计 108 页、1,879 条文字）** 通过常驻 MCP + `snapshot_version` 逐页核对，与 `inspect.texts` **24/24 完全一致**。
