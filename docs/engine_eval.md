# 几何库升级与对照验收

2026-12-15。主程序保持离线单文件。Curvo 0.3.3 已接入默认量算流程，负责疑似共边的低阶样条段求值和交点复核。geo-polygonize-core 1.3.0 已接管满足条件的水平直线、多段线和圆锥曲线分区的构面。原生混合曲线切分仍可通过 polygonize-eval 特性和独立工具复核。原有场景采样、来源追踪和 i_overlay 9.3.0 继续使用。

## 合成几何真值与重放

在安装了当前源码 PyO3 扩展的测试环境中运行。每次指定新的输出目录，避免覆盖旧证据。

```bash
.venv/bin/python scripts/eval/geometry_oracle.py --seed 731 --count 1008 --out outputs/geometry-731
.venv/bin/python scripts/eval/geometry_oracle.py --seed 731 --case 12 --out outputs/replay-731-12
```

每个编号生成一对 DXF：原始几何和经过平移、旋转、缩放的 INSERT。交替镜像，部分图形还反转实体顺序或方向。随机流由种子和编号独立决定，重放不依赖前序用例。CI 检查 36 组，夜间检查 1,008 组。`cases.ndjson` 记录每对图纸的原始真值、缩放、逐入口观测和失败项；失败时保留输入，若简单版也失败，优先用它重现。`--case` 始终保留图纸并追加渲染检查。任意失败返回非零。

12 类工况包括二次样条间及样条与直线的相切和微小交叉、圆弧与样条混合构面、五层孔洞、三多边形并集、外切和微交圆、三种岛屿填充策略、圆环填充和浅弧。独立参考为解析积分、Gauss-Legendre 求积及 Shapely/GEOS 并集。长度按倍率、面积按倍率平方对照。常规面积相对阈值为 `1e-7`，圆并集及填充为 `1e-6`，完整样条与圆弧混合面为 `1e-9`。相切必须无虚假样条面。填充与边界净面积分开检查。

每 16 轮取一整轮 12 类做跨路径检查：比较 inspect 与 PNG、PDF、SVG 的取景范围，读实际图像并用 PyMuPDF 独立栅格化矢量输出；实心填充墨迹比例容许 1 个百分点的边缘像素误差。非填充图检查非空绘制，不据此宣称曲线逐点相同。Diff 以原图自比为阴性对照，检查移动实体和仅修改 HATCH 组码 75（包括块内修改）。上述 Python 库只参与测试。

## 样条共边复核

构面前按参与构面的样条包围盒收集连通组。单段二次多项式样条仍先使用第二条曲线的仿射基把求交转为 `X(t)^2 - Y(t) = 0`，通过 polycool 解根并验证参数、残差、横穿和公共弦异侧。另一条路径针对具有公共单调投影的分段曲线：以正权齐次 Bézier 表示二次、三次和有理曲线。当相交参数段的控制多边形弯向相反或一侧为直线时，曲线高度差的导数单调，用 kurbo ITP 隔离极值和横穿点。两侧参数分别求解，不把采样弦上的比例当成曲线交点。

分段图函数路径每组 2 至 8 个来源、每个来源至多 16 个参数段。仅在整组可验证且每条曲线有至少两个交点时提交切分。多路交点还需把候选共点代回另一条曲线。按原参数区间积分，用同一构面分区内未移动的相邻样条面面积求和；其他独立边界仍需并集。`topo.lens_contacts`、`topo.spline_lenses` 和 `topo.lens_skip` 记录求交及部分拒绝原因。积分不改变 `approximate` 的拓扑口径。折返、同向曲率、相切、分段端点、预算超限或与直线切分冲突时可能退回原路径，不能据此证明任意样条组不存在闭环。

另有三种单段多项式分支。孤立开放三次自交时，消去两个不同参数的公共因子后，用 polycool 求解二次方程，核对两次求值与交角；它们是同一条曲线的两个切分位置。两条曲线升阶后若有相同且严格单调的投影参数，则对有向高度差分段求根。两边共享采样站点，交点以外也要对齐，避免不一致的弦产生假面。此时即使只有一个交点也需对齐。二次与三次曲线折返时，可代入二次曲线的隐式方程，用六次多项式的驻点分段，再以原曲线局部坐标求根。诊断见 `topo.spline_self` 和 `topo.common_projection`。这些分支不覆盖任意自交 NURBS。

先按选中的开放样条来源分组，再做弦连通判断。多个来源的包围盒相交时，即使未构成面，也不能把零面积当作精确结论。坐标很大时按投影步长和高度差分别检查浮点分辨率。已验证切分的纯样条分区对受保护的端点用局部舍入尺度，不按制图间隙的比例合并。显式正值 `--gap-tol` 启用补缝路径，不保证保留微小面。

带权二、三次曲线在输出弦之前，若内部控制点可能越出端点框，则对每个坐标求解 `N'W-NW'=0`，补入区间内的极值站点。长度细分阈值不再单独决定这两类曲线的取景范围。

```bash
.venv/bin/pytest -q tests/test_spline_conservation.py
.venv/bin/pytest -q tests/test_spline_branches.py
.venv/bin/pytest -q 'tests/test_spline_conservation.py::test_affine_lens[225]'
```

固定种子 712 生成 360 个仿射工况，编号不依赖测试执行顺序。其余用例用解析面积、独立求积和 ezdxf 回读核对升阶、插结、异权、三路同点、MINSERT 行列身份、嵌套变换、控制点和包围盒。以图元句柄与插入路径成对核对，不假设查询顺序等于文件顺序。

第一次构面后，按边收集各来源在四分点、中点、四分之三点的法向位置。出现可分辨间距时，取这条边及相邻边上的样条弦。用场景中经过图块变换的控制点和权重建立局部 Curvo 曲线，按原弦的参数范围裁剪。仅接受区间内、两侧代回残差达标、切线方向可区分的交点。每个交点保留两个原始参数。近切候选不作为横穿交点。

只对命中分区做第二次构面。每个参数子区间用八条弦表达，保留原始来源，窄缝处相邻直线的切点同步使用较小容差。结果仍按近似面积处理。显式指定正的补缝距离时沿用旧流程。当前限每分区 64 条候选弦、128 对包围盒相交的候选曲线。预算超限或复核失败时保留第一遍结果。此路径没有覆盖首次构面完全漏掉的交点或所有相切情形。

面积汇总在布尔运算前按单个轮廓的对角线计算过滤和去重尺度，并考虑局部坐标的浮点误差。净面积仍按包含深度扣孔与恢复岛。验收时设置 `CADPEEK_TRACE_JSONL`，可查 `topo.spline_partition`、`topo.spline_hit`、`topo.spline_tangent` 和 `topo.spline_rebuild`。行号仅对同一份场景有效。

## 原生字段独立核查

离线审计可选：`dwgread` 的 JSON 并不总是输出 `VERTEX_2D` 宽度。若已有独立构建的 LibreDWG 0.14，可用以下适配器读同一文件的内存字段。它不进入产品或发布物。`RAW` 为 `source-audit` 公开样本导出目录，`LINEAGE` 为边来源 JSONL；只核查字段时可用空文件。每次使用新的输出目录。

```bash
cc -O2 -I"$READER/include" scripts/eval/vertex_widths.c "$READER/src/.libs/libredwg.a" -lm -o "$OUT/widths"
.venv/bin/python scripts/eval/source_inventory.py tests/fixtures/public_dwgs "$RAW" \
  "$READER/programs/dwgread" "$LINEAGE" "$OUT/reference" --vertex-reader "$OUT/widths"
.venv/bin/python scripts/eval/native_fields.py tests/fixtures/public_dwgs "$RAW" \
  "$OUT/reference" "$OUT/fields.jsonl"
```

逐文件检查顶点句柄双射和所属多段线、顺序。`agree` 表示独立数值相符。`pre_2010_default`、`pre_2013_default`、`fit_default`、`decoder_default` 只说明值符合版本、表示或解码器默认值，不代表原文件独立存储了该字段，更不能据此推断实际几何法向或共面性。原生记录、投影记录和原始定义分别统计，实例次数不是独立源记录数。

## 大图规模基线

Linux 下使用 GNU time 和 timeout，按进程记录耗时、峰值 RSS、构建号和完整性。`flat` 生成 R12 独立 LINE，`tiled` 用多个不超过 200 行和 200 列的 R2013 MINSERT 表达同一组不相交线段。每条长度为 5。`oversized` 故意超出单阵列上限，校验降级。检查末页坐标、实例路径、总数、总长、零面积和完整性。默认运行十万、五十万和百万规模，不包含生成时间，不保证文件系统冷缓存。退出码 0 表示完整通过，1 表示错误或不符，2 表示存在降级、受控拒绝或超时。

```bash
.venv/bin/python scripts/eval/scale_baseline.py "$CAD_BIN" outputs/flat --mode flat
.venv/bin/python scripts/eval/scale_baseline.py "$CAD_BIN" outputs/tiled --mode tiled
.venv/bin/python scripts/eval/scale_baseline.py "$CAD_BIN" outputs/clamped --mode oversized
.venv/bin/python scripts/eval/scale_geometry.py "$CAD_BIN" outputs/matrix \
  --count 10000 --grid 128 --threads 1 4
```

默认预算下，百万独立直线和分块实例都应完整返回 `5000000` 长度、零净面积和零毛面积。`oversized` 应显式报告截断，不能按完整通过计数。`CADPEEK_WORKING_SET_MB=8` 配合一万独立直线可验证读入拒绝。工作集预留不等于操作系统的峰值 RSS；两个指标不可互相替代。基准运行会关闭可选的跨进程量算缓存。

全布局默认量算对大规模单空间直线网络先借用场景端点分区，再物化参与求交的边。按原有的空间、图层各自的长度中位数确定扩张量，保留两种任务需要的全部边，不能仅按端点度数剪枝。仅排除已证明是单边连通分量的直线，仍计入长度和处理数量。闭合轮廓、填充及非打印图层记录仍经原路径；开放曲线、显式补缝、过滤请求和复杂视口不能套用这个预分区。`area.sparse_plan` 记录直线、单边分量、保留边和任务数。可用 `pytest -q tests/test_loop_workspace.py` 验证受限预算下的内部交叉、跨层切分和闭合轮廓。

`scale_geometry.py` 对圆、闭合矩形、半圆弧加三角形、实心填充、二次样条加弦、密集直线网格分别计算解析真值。`--count` 是重复单元数，`--grid` 是每个方向的直线数；网格真值为 `(grid-1)^2`。HATCH 单独核对 `hatch_area`。所有面积按 `1e-9`、长度按 `1e-7` 相对误差验收，不因样条拓扑为 `approximate` 放宽面积阈值。各线程配置还必须给出相同的汇总数值和可信度。`results.ndjson` 保留真值、实际值、耗时、峰值 RSS、降级和退出状态。运行前选择新输出目录。

`tests/test_source_curve_metrics.py` 验证原生闭合样条、完整样条与直线拼接的边界、变换、绘制闭合边、块内曲线变更及编辑后重读。内核按连续段累积格林积分和曲线长度；有理段需要两阶数值积分相互核验。完整覆盖且节点未移动时，`topo.source_integral` 记录应用到拼接面的结果。此路径不对截断参数、重合贡献者或修补间隙做整段外推。带自交的源路径绝对有向面积不是奇偶填充并集。拓扑仍可能依赖采样，不能据此宣称任意曲线布尔运算都精确。

阵列单元共享不可变的插入字段和变换矩阵的非平移部分；各自保留原点、实例路径、行列号与包围盒。接口仍输出完整矩阵。可用 `scale_baseline.py --mode tiled` 验证末页身份、总量和 RSS；应使用相同输入文件和构建配置比较。

`tiled` 分开核对四条路径：实体末页按 Y 降序、X 升序等规则选择；实例末页按绘制顺序和阵列行列选择；`window` 在右上角只应命中一条线；`measure` 仍按全图算量。局部场景不进入全图缓存。`query.array_window` 跟踪顶层平面 LINE/POINT 阵列的候选单元数，最终结果还要按包围盒精筛。`query.array_page` 跟踪无框、无过滤、每格单个可见 LINE 或 POINT 的纯阵列模型分页。实例可跳过整块阵列；实体仍需按全体轻量锚点选出目标页，内存随总行数增长。复杂图块、视口或无法证明范围的情形保留常规展开和截断诊断。

## 切分曲线与实体来源

`test_divider_preserves_each_face` 独立计算横切样条后每个小面的面积、周长及总面积。仅在交点、源区间和边界连续性通过核验时使用原曲线积分。属于同一已核验分区、共享边界但内部不重叠的面可以累加；独立相交图元仍须求并集。`integrated_edges` 描述积分方法，不代表拓扑已证明精确。

CLI 和 MCP 的 `query`、Python 的 `query_entities` 先以 `source` 选择十六进制句柄，再以返回行的完整 `source_ref` 读取指定实例。保持文件、布局和旋转选项一致。`definition` 是放置前的解码记录，`display_text` 是场景显示文字；不能从解码默认值推断文件是否显式写入了字段。`HATCH` 的 `pattern_lines` 是原生图案线，不含渲染器补出的图案。`TEXT` 和 `MTEXT` 分别保留宽度比例和换行宽度。用 `measure --source` 或 `stats_drawing(source=...)` 读取原生标注时，`definition.measurement` 按 `measurement_unit` 解释，既不是覆盖文字，也不是非等比变换后的曲线长度。来源失效时须重新查询，不能沿用旧的 `source_ref`。

## 上游问题和官方用例

| 库 | 核对入口 | 本地验证与选择 |
| --- | --- | --- |
| acadrust 0.6.9 | [共边填充 #1254](https://github.com/hakanaktt/acadrust/issues/1254)、[文字基线 #1262](https://github.com/hakanaktt/acadrust/issues/1262)、[删除后成员关系 #1268](https://github.com/hakanaktt/acadrust/issues/1268) | 从 bc97a4c3 升至 [26fd980a](https://github.com/hakanaktt/acadrust/tree/26fd980ae07da51ed6032bfbb777b04b4358e8e7/tests)，相差 137 次提交。用同一套新版官方测试分别链接两版库，结果见下表。 |
| tiny-skia 0.12.0 | [PNG 编码耗时 #203](https://github.com/linebender/tiny-skia/issues/203) | 从 0.11.4 升级。整图、瓦片共享 image 快速 PNG 编码，按需解除预乘。与新版原生编码解码后的透明、半透明、不透明像素逐一比较。 |
| Curvo 0.3.3 | [官方求交示例](https://docs.rs/crate/curvo/0.3.3/source/examples/intersect_curves.rs)、[一次曲线 #122](https://github.com/mattatz/curvo/issues/122)、[非夹持节点 #104](https://github.com/mattatz/curvo/issues/104)、[离散可重复性 #105](https://github.com/mattatz/curvo/issues/105) | 无界面运行六点三次插值曲线与单位圆求交，核对两边交点及重复采样。另测带权四分之一圆和非夹持拒绝路径。避免使用 discontinuity_iter，未用 try_length 替换现有长度算法。 |
| geo-polygonize-core 1.3.0 | [官方 README](https://docs.rs/crate/geo-polygonize-core/1.3.0/source/README.md)、[分区共边 #1391](https://github.com/graydonpleasants/geo-polygonize/issues/1391)、[分区对照 #1513](https://github.com/graydonpleasants/geo-polygonize/issues/1513) | 运行官方方形示例、嵌套孔洞、窄缝、近重合折线、反向重复边。浮点模式，显式切交点，保留来源。当前只测单空间整批构面，未验证分区算法。 |
| i_overlay 9.3.0 | [等价区域 XOR #110](https://github.com/iShape-Rust/iOverlay/issues/110) | 继续锁定现有版本。仅凭 XOR 结果不足以判定图形等价。 |

| acadrust 官方测试名 | 旧版通过 | 新版通过 |
| --- | ---: | ---: |
| render_hatch_adjacent_loops | 1/3 | 3/3 |
| render_text_saved_baseline | 1/2 | 2/2 |
| remove_entity_membership | 0/7 | 7/7 |
| hatch_explode_spline_boundary | 1/1 | 1/1 |

这些用例检验上游库自身的行为。项目有独立渲染和量算逻辑，需另外比较实际 CLI 输出。

## 局部构面与依赖兼容

Curvo 依赖 geo 0.33.1 和 i_overlay 4.5.x。geo-polygonize-core 1.3.0 依赖 geo 0.32.0 和 i_overlay 4.0.x，原始依赖组合无法解析。第 116 轮在工作区对 geo 0.32 使用[本地版本转发](../rust/crates/geo-compat/src/lib.rs)，只导出锁定的 geo 0.33.1。第 119 轮起默认 CLI 和 Python 核心都编入构面库及转发包。独立工具继续按原锁文件编译。转发仅验证当前调用子集，上游版本兼容后删除 patch 和转发包，再跑两份锁文件的对照。

在 rust/cadpeek_rs 运行 `cargo +1.98.0 test --locked --offline --no-default-features --features cli,polygonize-eval --lib`，再用同样选项将 test 换为 build、--lib 换为 --example mixed_compare。对每组原图实体行运行 `mixed_compare FILE --detail`，按行输入 JSON 数组。结果的 outcome.polygonizer 给出引擎和回退原因，geometry.polygonizer.holes 单列孔归属、点列和全部有向来源。用 [verify_shell_walks 和 compare_faces](../scripts/eval/mixed_faces.py) 核对 GEOS 与独立验收程序。旧的 mixed_intervals 严格历史面积比较会拦截已变动的浮点尾数，须另外保留面积差异。

仅在同一已知水平面、弦数不超过 4096、输出环有效且全部有向来源核对通过时使用库的外环。逐边回查重合弦的所有贡献，核对代表编号和全边界来源。任一面失败则整组沿用已有结果，取消请求单独中止。原生曲线求交和面积修正仍由现有路径负责。禁用 polygonize-eval 只关闭混合曲线对照。普通工程量算不依赖试验程序。

### 正式量算的水平分区

[调度器](../rust/cadpeek_rs/src/scene_ir/stitch.rs)在未指定正补缝距离、同一已知高度且全部有来源的 LINE、LWPOLYLINE、POLYLINE、ARC 和 ELLIPSE 分区中启用[库构面](../rust/cadpeek_rs/src/scene_ir/polygonize.rs)。先保留原始参数区间、归并端点和重复边，再清除悬边与桥。库按合并后的边编号返回有向环，项目按同一编号恢复全部原始贡献及图层。对每个环核对闭合、方向、代表编号、完整边界和坐标，检查所有存活边覆盖、面数、孔和精度。通过后跳过旧半边图的构建和走面。嵌套的独立闭环继续由现有量算层扣孔。

第 132 轮起同一水平面的 SPLINE 也可按完整采样弦构面。每条弦必须可反查原始参数区间。合并边存在多个样条贡献者时退回。端点归并后保留移动来源，逐面核对移动边数和近似标志。

第 139 轮起可混合三向分支与四向穿越。每个四向节点的两对相对边分别须属于同一来源弦，在相同的内部参数上方向相反。完全由双侧共用边组成的面必须在自身边界上有通过上述核验的节点。切分的普通样条弦仍要求所在的连通分量有四向穿越且无三向分支。端点移动的弧和近似切分的弧保留来源及近似标志，检查弧参数、面积修正和正弧长。曲线贡献冲突、还原后面方向冲突、孔洞、来源或高度缺失、斜面、异高及未经核实的穿越仍整组退回。

原始分区和合并边各限 16384 条。库的输入限额保持每批 4096 条存活边。超出一批时，按剪枝后连通分量的包围框合并嵌套、接触或重叠的组，独立组才允许分批。按每个连通分量核对有界面数，按分量最小节点及原有向边次序恢复分页。单组超限、库异常或内存预算不足则整组沿用旧路径，取消请求直接中止。跟踪事件 `topo.polygonizer_batches` 给出每批边数。库仍按给定弦图构面，原生曲线漏交可能影响输入。

设置 `CADPEEK_TRACE_JSONL` 可在 `topo.polygonizer` 查看选用引擎或退回原因。用 `CADPEEK_POLYGONIZER=legacy` 启动新进程可强制回退，进程内固定选择以保持缓存一致。复核入口为 [test_line_faces.py](../tests/test_line_faces.py)，指定 `MAIYULAO_CAD_BIN` 后运行 `python -m pytest -q tests/test_line_faces.py`。用默认和回退两种模式分别核对 measure、loops 和 audit 的完整输出。

### 曲边填充的面积和显示

第 134 轮将填充圆弧和椭圆弧统一交给 Kurbo 0.13.1 求值。锁定版的 Arc::area 计算完整椭圆，只用于单条整周曲边。部分弧、带孔环和重叠环依旧需要按样式解算。锁定版 acadrust 的 Hatch::area 按环包含深度累计，不能代替相交边界的布尔运算。i_overlay 使用临时细化环，整周取两倍现有面积采样步数，按扫角分配并沿用原点数预算。显示、包围框和视口裁剪仍用轻量点列。按来源查询区分显示采样面积、实际采用值、修正及回退原因。修正量不能当成误差上界。详见[第 134 轮](scene_ir_worklist.md)。

### 直线与样条相邻多交点

第 135 轮将混合构面的有限直线求交接入默认量算。按原控制点的包围框查询当前选择中存在的直线，先核对两侧参数、残差、横穿方向和高度，再在分区前同时切分双方。样条仍沿用 Kurbo 积分与八段图连接。带修正的边须有来源区间、有限修正和正长度，重合多来源及无法核实的四向节点仍退回。保留低阶多项式范围外的原路径，直到有理积分与非单调曲线的多交点具备同等回代和面积证据。参见[第 135 轮](scene_ir_worklist.md)。

## 复测

在仓库根目录运行。先按 [逐层核对说明](layer_review.md) 生成同一批图纸的 summary.json 和 raw。下列离线命令要求两份锁文件对应的源码已在本地缓存。使用默认 target 目录。

```bash
cargo +1.98.0 test --manifest-path rust/cadpeek_rs/Cargo.toml --locked --offline --workspace --no-default-features --features cli
cargo +1.98.0 test --manifest-path rust/cadpeek_rs/Cargo.toml --locked --offline --no-default-features --features cli,engine-eval --example curve_compare
cargo +1.98.0 build --manifest-path rust/cadpeek_rs/Cargo.toml --locked --offline --no-default-features --features cli,engine-eval --example curve_compare
cargo +1.98.0 test --manifest-path scripts/eval/polygonize/Cargo.toml --locked --offline
cargo +1.98.0 build --manifest-path scripts/eval/polygonize/Cargo.toml --locked --offline
python3 scripts/eval/engine_compare.py .oracle_eval/review-model > .oracle_eval/engine-comparison.jsonl
```

默认在公开图目录按文件名和 SHA-256 匹配，可传入 `--drawings` 指定其他目录。只读可信采集目录。每个进程限时 120 秒、地址空间 6 GiB。每图一行 JSON，包含退出码、耗时、可用时的峰值内存和诊断。任一子进程失败或图纸不匹配，整批完成后返回 1。退出码 0 只表示执行成功，仍需检查跳过原因、精度、输入覆盖及面数。空输入不计作有效构面案例。

## 接入后的实测

15 张公开 DWG、9 张隔离 DXF 的来源和面积分组均能对账。22 张的环数与净面积保持不变。60 米外框的隔离件此前漏扣约 0.005827 平方图纸单位的小孔，本次扣除后输出为 3,599,999,999.99。该数值经过输出精度舍入。

食堂图 269,681 条开放线段中，有一个 4,553 条线段的分区需要重建。选中 27 条样条弦，复核 31 对候选曲线。块 58EE8 中，A2BA0 与 A2C48 在 (49425.270331895794, 11401.26634543598) 相交，A2BA1 与 A2C47 在 (49425.17085083994, 11419.266053260715) 相交。将两侧参数代回独立 DXF 样条求值器并应用图块变换，最大位置偏差 4.37e-11 毫米。两个交点均出现在相邻面顶点中，两对来源没有再共用同一条构面边。

该分区从 129 个面变为 126 个，整图从 17,659 环变为 17,656 环。净面积从 1,933,616,020.81 变为 1,933,616,020.82 平方毫米。独立求值只复核指定参数上的位置，不能证明整图面积或交点全集。下方全量对照的两版均已接入 Curvo。

## 开放线段方向判断回归

2026-12-13。仅把开放线段切分时的方向判断交给 robust 1.2.0，保留切分、构面和面积规则。旧实现对 (0,0)、(1,1+f64::EPSILON)、(4,4) 的负方向断言失败。换库后该用例通过。已核对[坐标方向讨论](https://github.com/georust/robust/issues/34)，本地运行上游两项 orient2d 测试，包括 1,000 组方向符号样本。上游符号测试没有覆盖所有切分参数的精度。

两版 debug CLI 分别扫描 1,050 和 887 条路径，共 1,937 条，按主文件 SHA-256 去重为 1,879 份。对比 Model 量算，包含非打印层，每进程一个 Rayon 线程。首轮每版 8 个进程，中断后校验已完成记录再降至 6 个进程。单图时限 100 秒，工作集和地址空间上限 1,536 和 3,072 MiB。两版各 1,891 条出数，重合 1,888 条，各有 3 条仅本版超时。将任一版超时或资源受限的 33 条在两版各以 4 个进程、360 秒、3,072 和 6,144 MiB 重测。

| 最终状态 | 两版逐路径一致的条数 |
| --- | ---: |
| 返回量算数值 | 1,918 |
| 闭环不完整，面积不可用 | 15 |
| 复测仍超时 | 3 |
| 空文件 | 1 |

两版 CLI 输出的净面积、毛面积、总长度、单位、精度和记录的完整性标记均无差异。536 条标为 exact，1,382 条标为 approximate。132 条缺少物理换算尺度。另有 1 条有数值且带降级标记，闭环标记完整。这些数值仅用于版本回归，不能据此推断工程量真值、外参完整性或逐边拓扑一致。此次没有全量核验绘制结果。

两版用各自固定的 CAD_BIN 运行 `scripts/eval/area_sweep.py`，保持目录分组和顺序相同。中断时用 `--resume-from` 指定旧报告，`--out` 指定新文件。重测时每版均传两次 `--retry-from`，分别指向两版首轮报告。报告仅保存在本地。

```bash
python3 scripts/eval/area_compare.py before.jsonl after.jsonl --expected 1050 887 --retry before-retry.jsonl after-retry.jsonl
```

对照按分组和路径指纹配对，核对输入内容及预算。返回 1 表示有变化、异常或证据不全，2 表示结果一致但有未出数或降级，0 表示全部出数、无降级且一致。本轮复测合并后返回 2。

## 直线求交与独立分区验收

2026-12-13。geo 0.33.1 的 `line_intersection` 负责判定线段是否在内部横穿。切分比例继续使用原边方向行列式，保留 EdgeSource 的有向区间。试验版将交点 XY 投影回原边，收窄至直线后仍有 10 条路径净面积改变，已弃用。曲线复核、吸附、近接触和生产构面规则保留。

回归使用原先两组 1,937 条路径，主包 dev 构建单次加 `--config 'profile.dev.package.maiyulao-cad.opt-level=2'`。最终版 6 进程，每进程单 Rayon 线程，100 秒，工作集 1,536 MiB，地址空间 3,072 MiB。旧版和新版首轮超时或资源受限的并集为 30 条，按 4 进程、360 秒、3,072 和 6,144 MiB 重测。旧版复用同预算的历史记录，未同时重跑。1,918 条共同出数记录的净面积、毛面积、总长度、精度、单位和完整性标记无变化。新增 3 条出数，合计 1,921 条，另有 15 条不可用和 1 个空文件。食堂样本净面积仍为 1,933,616,020.82 平方毫米。

| 问题 | 路径数 | 复核依据 |
| --- | ---: | --- |
| 外部参照未解析 | 12 | 活动场景有缺失的插入引用。不能据此判定文件在磁盘上不存在。 |
| DXF 结构异常 | 1 | recovered_errors 为 1，skipped_records 和 unknown_entities 均为 0。ezdxf 严格读取遇到没有 SECTION 的 ENDSEC。 |
| 切分超限 | 1 | 71,380 条边，记录到 1,500,203 个有效切分，超过 150 万限制。 |
| 整图布尔运算超限 | 1 | 38 个轮廓，分批后保留 990,822 点，再加入 89,950 点超过 1,048,576 点。 |
| 图层面积降级 | 1 | 整图有数值。局部 3 个轮廓中有两段扫角相反的弧，面积基准约 4.74e-14，预计 535,853,060 点。未据此删除窄面。 |
| 超时 | 3 | 跟踪均出现百万点以上的曲线布尔运算。最终版首轮仍超时，调低并发并扩大预算后约 78、98、126 秒完成。未隔离编译优化的影响。 |

独立验收从一个目录的 516 份去重 DXF 中读取模型空间可见、位于 XY 平面的 LINE。按交点连通性分组，每图最多三组，排除带孔、退化和对第二种精度网格不稳定的分区。只验提取的直线子图，不验证原图中的图块、曲线或整图工程量。临时 DXF 和原记录之间按直线顺序映射原始句柄。GEOS 复核面边界上的来源集合，Rust 单元测试另验切分参数方向。面级来源相同不能证明逐边参数一一对应。

```bash
cargo +1.98.0 build --offline --locked --manifest-path scripts/eval/polygonize/Cargo.toml
CAD_BIN="$NEW_CLI" python3 scripts/eval/line_partitions.py "$DXF_DIR" scripts/eval/polygonize/target/debug/cad-polygonize-eval "$REPORT" --baseline "$OLD_CLI"
```

220 份文件、471 个分区、7,514 个 GEOS 参考面。新旧程序的量算数值逐组相同。456 组量算与参照一致，454 组 geo-polygonize-core 面数量和面积与参照一致，452 组面来源与面积匹配，三项同时通过 438 组。工具按预期返回 1。15 组量算差异中，14 组同时通过独立构面和来源核对，应优先核查吸附和包含层级。其余差异也保留在本地报告中。生产构面暂未切换。

## 直线分区首次差异复核

2026-12-13。按源文件 SHA-256 和有序句柄重新提取 14 个 LINE 子图。逐组验证原始坐标、GEOS 参照、geo-polygonize-core 的面面积和来源集合、基线 CLI 量算。下表序号是本次本地清单的零基序号。未指定正的补缝距离，切分先于端点聚类。

| 第一次偏离 | 分区序号 | 证据 |
| --- | --- | --- |
| 交点切分 | 0、7、8、9、10、11、13 | 相比逐条原线求交的参数集合，多出 17 个切点，缺少 9 个。 |
| 端点聚类 | 1、3、4 | 切分一致，近邻端点被平均合并，额外闭合约 140 平方图纸单位。 |
| 孔洞解释 | 2、5、6、12 | 有界面数及总面积已对上，随后按连通图深度重组，分别扣除约 6.50634、2112、1406.40000、1897.08523 平方图纸单位。 |

每组在独立测试进程中跑九种设置。仅把端点聚类容差收紧至局部对角线乘 512 个双精度机器 epsilon，10 组总面积恢复。仅收紧切分判定，3 组恢复。仅保留最小有界面，4 组恢复。第一次偏离和能修正最终数值的步骤可能不同。

默认结果未发现末端去重或过滤导致的首次偏离。分区 8 和 9 在收紧切分及聚类后各出现一个极小面，面积约为 2.47e-13 和 1.58e-13，仍小于构面阶段阈值。保留最小面并同时降低构面面积阈值后，14 组的毛面积、净面积、176 个面的面积及来源集合通过相对误差 1e-7 的对照。切分参数按每个来源单独复核。来源集合没有证明每个面遍历边的方向。试验只在测试编译时启用。

沿用 geo 和 robust 判定线段关系，优先分离真实交点和显式补缝，保持原始边区间。geo-polygonize-core 继续独立复核最小面。接触孔洞的工程含义需要单独确认，不能用子图全部有界面之和代替所有业务净面积。保留 i_overlay 及现有扣孔规则，未修改生产默认值。

复查时使用同版本 CLI 和由 `cargo +1.98.0 test --offline --locked --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib --no-run` 生成的库测试程序。入参为本地原图目录、通过构面及来源校验但量算不同的 JSON 记录数组、CLI、测试程序、构面程序、新报告路径。

```bash
python3 scripts/eval/line_divergence.py "$DXF_DIR" "$CASES" "$CLI" "$LIB_TEST" "$POLYGONIZER" "$REPORT"
```

## 直线构面独立报告

单图、单布局下可用 `measure --line-faces --json` 或 `audit --line-faces --json`。MCP 统一经 `cad_eval` 调用 `cad.measure(path, { line_faces: true })` / `cad.audit(path, { line_faces: true })`（旧 `cad_measure` / `cad_audit` 工具已于 `v13.0.0` 移除）。报告按场景空间分开处理可见 LINE，沿用图层和区域过滤。纸空间坐标为布局投影坐标。只加总场景 XY 中的有界轮廓，单位是坐标单位的平方。独立嵌套轮廓会重叠计入，不能当成工程净面积。没有改动默认闭环缓存或量算口径。

```bash
maiyulao-cad measure drawing.dxf --layout Model --line-faces --loops --limit 20 --offset 0 --json
```

- `line_faces.total` 和 `area_sum` 保留构面得到的全部轮廓。显式补缝、孔洞扣除、物理单位换算和 `--min-area` 只影响常规量算。输入不完整或构面超限时查看 `complete` 和 `reasons`，两个面积和均置空。内存预留失败会返回资源错误。
- `--loops` 同时返回 `line_faces.faces`。按 `next_offset` 翻页，`--offset` 不翻动常规闭环。边号从零起，最后一条边回到首点。每条来源记录包含文档号、句柄、插入路径、图层、场景行及弦号。区间沿面边方向排列，反向时起点参数更大。参数针对场景中的弦，若源线经历裁剪，不能直接解释为裁剪前的参数。
- `stable_total` 和 `stable_area_sum` 排除标记为 `needs_review` 的轮廓。标记条件为两倍面积除以周长不超过局部分区对角线乘 512 个双精度机器 epsilon。这是筛查数值敏感轮廓的经验规则，不能证明几何真伪。低于切分或聚类精度的结构可能在构面前就已合并。`complete` 只描述处理是否完成，需另看 `review_count`。

2026-12-13 使用锁定的文件哈希和有序句柄重放。重点 14 组的 176 个面和 943 条有向来源记录全部对齐，待复核 0。扩展到 471 组后，原始轮廓 7,515 个，其中 470 组直接对齐。单列 1 个待复核面后，471 组的 7,514 个稳定面与 GEOS 的来源集合和面积对齐。对全部 35,596 条来源记录检查了句柄、弦号和两端参数回代。三个命令入口的直线报告汇总相同，原有净面积、毛面积和线长与历史清单逐项一致。这里的回代验证针对按原顺序重新生成的 LINE 子图，未验证裁剪前的参数、混合曲线和整图工程语义。

第 216 号分区（从零开始）的第 10、11、12 条线（从一开始）形成面积约 8.53e-14 的薄三角形。GEOS 单独对三条线构面可以生成一个三角形，放回 91 条线时共得到 32 个面。程序保留 33 个轮廓，其中 1 个待复核。该面的两倍面积除以周长约 2.84e-14，局部精度约 2.10e-11。重点分区 8 和 9 的小面仍保留在稳定集合。未经独立工程量真值核验，继续保留现有扣孔与布尔运算。

```bash
CAD_BIN="$NEW_CLI" python3 scripts/eval/line_faces.py "$DXF_DIR" "$LINE_MANIFEST" "$OUT_JSONL"
```

清单接受 `line_partitions.py` 的 JSONL 或其记录数组。结果按清单序号对照，`errors` 记录稳定集合及来源回代的失败，`review` 单列需复核的轮廓。退出码 0 允许存在待复核轮廓。

## 混合曲线局部分区验收

2026-12-13。独立的 `engine-eval` 入口使用 Curvo 对局部分区内不同图元的曲线段求交。直线保留原线比例，投影圆弧和椭圆用有理二次段表示并回算偏心角，样条保留原节点参数。验收端按两套节点域转换后用 ezdxf 重新求值。用两种离散精度的 GEOS 参照复核交点计数和位置。分段交界的相同交点按图元对归并。这不能证明相切和微小间距的精确拓扑。

每个非一次曲线段取 32 个等参数区间，加入交点。两个构面器读取同一组局部弦，按面比较边来源编号和折线面积。构面器在面边增加了未经原曲线验证的切点时，保留待复核。分区限 32 个实体、64 个曲线段、256 对包围盒候选。没有切换默认构面器，也没有用折线面积替代工程净面积。

六个四类图元同时出现的合成分区覆盖带权及普通三次样条、非零起始节点、大坐标平移和缩放。每组十个交点、七个面，全部通过。真实数据从模型空间顶层 XY 图元按离散后相交关系分组，每图至多三组，重建副本时按顺序保存原句柄。原始 DXF 图块、裁剪、同一图元自交、整图曲线面积均不在这次验收范围内。

初始基线从 60 份实际 DXF 取出 116 个分区。15 组的 48 个面通过对照，36 组双方均未构出面，65 组待复核。无面组不能证明真实图纸应该开放。以下按首次未通过的检查分类。

| 检查结果 | 分区数 |
| --- | ---: |
| `ambiguous_hits` | 1 |
| `ambiguous_split` | 2 |
| `contact_count` | 28 |
| `face_count` | 4 |
| `face_sources` | 2 |
| `matched` | 15 |
| `near_tangent` | 23 |
| `open` | 36 |
| `overlap` | 1 |
| `unexpected_chord_split` | 4 |

### 2026-12-13 原始参数与分区复测

按原始文件 SHA-256、有序句柄和图元类型回放。以下编号沿用基线 JSONL 的从零开始的记录号，前六条为合成对照。真实分区中 53 组的 215 个面通过来源和面积对照，62 组双方无面，1 组待复核。原来 15 组匹配和 36 组无面均保持原状态。合成对照另计，6 组均通过。

全目录重扫 516 份 DXF，按新节点精度重新分组后，115 组保留原有输入。第 114 号多纳入一条直线，交点由 24 个增至 26 个，面由 14 个增至 15 个。两套输入各自通过双引擎对照。原 11 个图元连续执行 8 次均得到 14 个面。重扫共 216 个面，固定清单共 215 个面，跨版本比较以固定清单为准。

| 原因 | 原分区数 | 有面一致 | 双方无面 | 待复核 |
| --- | ---: | ---: | ---: | ---: |
| 交点数量 | 28 | 12 | 16 | 0 |
| 近相切 | 23 | 17 | 6 | 0 |
| 面数或来源 | 6 | 4 | 2 | 0 |
| 其余待查 | 8 | 5 | 2 | 1 |

直线对使用 geo 的有限线段求交，重合区间记录两端并保留各来源。直线与二、三次有理 Bézier 在齐次控制点上构造直线方程，由 kurbo 求根，Curvo 回代。其余曲线对继续使用 Curvo，端点近切的两段圆锥曲线另查控制三角形相对共切线的位置。求解残差与顶点合并精度分开。验收使用未按 knot_tolerance 舍入的节点构造 ezdxf BSpline，另在单位圆坐标中检查有限直线与椭圆、圆弧的交点。第 22 号排除了超出端点精度的候选，第 114 号补查了样条内部节点。

各段从 32 个区间起步。第 11、12、18、52、53、54、61 号存在弦与直线的额外交叉，在原参数域局部加密，每分区最多补 512 个点。独立检查覆盖未参与成面的弦。未核实交叉和耗尽预算均阻止通过。使用相同的切点对照两种构面器，保留已有计算入口。

| 分区 | 原差异 | 复测面数 | 核对内容 |
| --- | --- | ---: | --- |
| 19 | 面数 | 17 | 避免构面时再次将端点投影到邻线 |
| 44 | 面数 | 0 | 保留间隙，粗网格会形成 1 个面 |
| 56 | 面数 | 0 | 保留间隙，粗网格会形成 1 个面 |
| 58 | 面数 | 1 | 核对边来源和折线面积 |
| 64 | 来源 | 4 | 逐面核对来源集合和折线面积 |
| 65 | 来源 | 4 | 逐面核对来源集合和折线面积 |

### 2026-12-13 同心弧复核和正式程序并行对照

第 35 号原先因精度不足停止。两对同心圆弧的最小半径差约 6.18e-13 图纸单位。对同心且半径不同的圆直接排除互交，按半径差的四分之一限制顶点合并精度，并把相邻弧的角度站点同步到各自半径。小于等于局部对角线乘 32 个双精度 epsilon 时仍需复核。此组复测有 22 个接触位置、4 个面，原曲线方案与独立构面器的面积及边来源一致。旧量算分区流程得到 6 个面，默认量算保留原结果。

原清单 116 个分区重新回放，54 组共 219 个面通过复核，62 组双方无面。使用 `--groups-per-file 12` 重扫 516 份 DXF，62 份贡献了 157 个分区，73 组共 314 个面通过复核，84 组双方无面。合成对照 6 组另计。ezdxf 验收脚本对常规读取异常及句柄冲突使用 recover 并检查审计错误，5 份恢复成功，2 份贡献了 3 个分区。恢复范围、审计修复数和文件哈希写入输出旁的 `.reads` 文件。恢复件标记为独立句柄空间。未修改原图或 Rust 读图器。含内环的分区使用 GEOS 分别复核外环和含孔单元，工程计量规则不由此推断。

`measure --mixed-faces --json` 与 MCP `measure(mixed_faces=true)` 在单一布局、相同图层和可见性范围内，对不同类型的开放 LINE、ARC、ELLIPSE、SPLINE 按空间和包围盒分区。每次取最多 128 组，按 `next_offset` 续页。用 Rayon 同时执行当前拼接和原曲线切分，比较面数、逐面实体行集合及面积。候选面保留折线面积 chord_area，按有向边补回圆弧和椭圆弧面积，重复来源只计一次。独立构面器比较 chord_area，量算对照使用修正后面积。含 SPLINE 的面仍有采样误差。分区上限 32 个实体，边界截断、预算超限或输入不完整时报告 review。分区索引和实体行仅在当前场景有效。两条分支共用半边构面逻辑，第三方 geo-polygonize-core 单独离线复核。对照不会更改净面积、补缝、扣孔、去重或过滤。

侧视成线的圆弧按投影极值分成单调区间，分别回算原始角度。同一点可对应多个角度。仅投影行列式为零时进入此路径。非平行直线端点落在另一条线内部的舍入接触单列为 tee_joins，距离同时受局部顶点精度和两条线较长者的 32 倍机器精度限制。此规则只用于候选对照。

大分区验收可运行 `python3 scripts/eval/mixed_blocks.py "$CAD_MIXED_COMPARE" tests/fixtures/public_dwgs "$SHADOW_JSONL" "$CAPTURES" "$NEW_OUTPUT"`。按原图哈希和原始来源行重放，保留所有求交未决对。NetworkX 在实体接触图上提取双连通分量，核对每条接触关系只出现一次，再用 Rust 回放不超过 32 条实体的混合小组。分量可能共享实体，局部面积不能汇总为原分区净面积。

`scripts/eval/mixed_shadow.py` 比较 CLI 原输出与去除对照字段后的输出，检查分页连续性。退出码 0 仅表示原输出未变且报告可读。独立验收按原句柄分组，CLI 按场景计算包围盒分组，两份统计不能直接相加。

对 60 份原图的模型空间检查了 1,683 个 HATCH，仅 4 个有边界句柄引用，与这些分区没有命中。公开样本几何参照检查通过 37 项，跳过 9 项，含 3 项净面积不稳定、2 项路径退化、4 项投影长度未核实。工程扣孔、合并和过滤仍需与原图版本、实体句柄、单位、计量范围和审核量对应的清单。保持现有半边构面和 i_overlay。

工程量规则另用可手算轮廓验证，外框并集 120，孔洞并集 24，孔中岛 0.25，净量 96.25，另有一个重复轮廓和一个低于本地面积阈值的轮廓。三种尺度与两种遍历顺序均通过。这不代表混合分区已获得工程量真值。

```bash
cargo +1.98.0 build --offline --locked --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli,engine-eval --example mixed_compare
cargo +1.98.0 build --offline --locked --manifest-path scripts/eval/polygonize/Cargo.toml
CAD_MIXED_COMPARE=rust/cadpeek_rs/target/debug/examples/mixed_compare
export CAD_MIXED_COMPARE
python3 scripts/eval/mixed_faces.py "$CAD_MIXED_COMPARE" scripts/eval/polygonize/target/debug/cad-polygonize-eval "$NEW_REPORT" --directory "$DXF_DIR"
python3 -m pytest -q tests/test_mixed_faces.py
```

在上述目录命令后加 `--manifest "$BASELINE_JSONL"` 可按同一批原图重放，缺失图纸或图元类型不一致会导致验收失败。去掉目录参数只运行六个合成分区。脚本遇到未通过的分区或读取失败时返回 1，本轮固定清单和扩展扫描均返回 0。单独调用 `mixed_compare` 可取得局部原点、来源行、曲线段、参数、交点和有向面边。返回候选结果仍需通过独立脚本验证。

### 混合分区逐边追踪

以 `engine-eval` 编译的 `mixed_compare FILE --review` 导出所有待复核、来源、面数和面积不同的分区。每份捕获用文件 SHA-256 前八位加 `.audit` 命名，放在独立目录。使用 `python3 scripts/eval/mixed_diagnose.py "$SHADOW_JSONL" "$CAPTURES" "$OUTPUT_JSONL"` 复核分区顺序和实体身份。旧流程导出有向采样弦与比例区间，候选曲线导出段号和原始参数。脚本先按来源集合及出现次数抵消共同面，余下面单列两边独有的来源。面积排序不能证明两个面是同一个面。

用 `python3 scripts/eval/mixed_replay.py "$SHADOW_JSONL" "$CAPTURES" "$REPLAY_JSONL"` 回放。端点试接按 joins 顺序对应 trials 下标的二进制位，0 为原始候选弦图，面积按独立外环列出，未扣孔。试验移动第一条直线的端点，直线内部接触则在第二条线上插入该点。只检验连接的影响，不能据此推定设计意图。弧段面积试验只处理有向来源唯一的直线和圆锥曲线。大分区按原曲线求交试拆，无法判定的对保留在同组。脚本检查来源守恒及已记录接触不跨组，不能证明求交器从未漏报。

15 份公开 DWG 的 748 组中，134 组面来源分歧分属两个图块模式。131 组采用不同的大面边界，另 3 组的分隔线一端接近另一条直线内部。51 组旧流程输入不完整，实际过滤 58 条极短弦。45 组超限分区的 33,951 个图元按采样线相交关系试分后，8 组的最大连通分量已不超过 32 个图元，共有 286 个可继续复核的小型混合分量。17 组有 45 对低于分辨精度的同心弧，5 组缺失的 10 条开放弧均已进入闭合轮廓。试分和网格试验只用于诊断，不能替代原曲线求交或决定扣孔。

### 工程量清单复核

`python3 scripts/eval/quantity_review.py "$FIRST_XLSX" "$SECOND_XLSX" "$SHEET" "$LOCAL_JSON"` 读取项目编码、名称、单位和数量四列，保存来源文件哈希和工作表行号。仅单列单位换行差异。重复编码、缺行、名称、数量或其他单位差异返回 1。两表数量一致只能作为候选，每条仍需绑定原始图纸版本、实体范围、计量口径和审核凭据。实际清单及核对结果保留在本地，不纳入公共仓库。

## 接入前的升级基线

同一批 24 张图使用升级前后的 debug CLI 逐张运行，默认布局、PNG 最长边 1000 像素，Rayon 线程数设为 4。inspect 的 inspect 对象、measure、measure --loops --no-vertices、audit 以及 render 除输出路径和文件大小外的报告字段均无变化。每张图的三个净面积字段一致。食堂图仍有 17,659 个闭环，净面积为 1,933,616,020.81 平方图纸单位。

PNG 解码后的 RGBA 和尺寸 24 张逐一相同，总字节由 2,220,459 降至 1,333,394，减少约 40%。整批 render 单次累计耗时由 5.69 秒变为 5.45 秒。测试期间有其他进程运行，未据此判断稳定提速。该对照只能说明样本内升级前后一致，不代表所有图都有独立工程量真值。

15 张公开 DWG、9 张隔离 DXF。隔离件包含同一几何的不同外框，统计按文件累计，不能视作独立曲线数量。样条工具读取当前原图内的 SPLINE 定义，不展开 INSERT，也不使用最终世界坐标。构面工具重放既有 schema 7 采集的 open 线段，排除原生闭合轮廓，不包含完整面积过滤和扣孔流程。

- 293 条定义中对照 291 条，含 32 条非单位权重样条。2 条仅有拟合点。总计 95,238 个 XY 样本中，88,527 个直接求值点的最大距离为 1.63e-11，6,711 个反投影点为 8.41e-4，单位均为图纸坐标单位。Curvo 使用现有采样位置对应的参数，未独立验证采样密度、曲线总长或最终面积。
- 构面进程 23 张正常返回，其中 4 张没有开放线段。食堂图 269,681 条开放线段，在每空间 600 万和 4,800 万候选对上限均停止。复测可在构面程序的原始 JSON 参数后附加 48000000。上限由验收程序设置。
- 两组同圆近重合弧在原路径均为零环。浮点构面各产生 18 和 28 个极小面，面积合计分别约 3.46e-14 和 1.48e-13 平方图纸单位。反向重复共边能保留面级的两个来源，逐边只能拿到其中一个。全局加大吸附距离会危及窄缝。
- 同一弧和样条组合换四种外框，开放弦段构面面积均约为 0.003498，原路径拼接面积均约为 0.005827。两套路径都缺少独立真值，不能将差值直接算作任一库的面积误差。下一步优先对照原曲线交点与参数区间，再决定如何构面。

## 三维接触、分层构面和投影匹配

以下命令从仓库根目录运行。SCENE 为原始场景清单，DEPTH 为 mixed_depth_probe 的输出，DWG 为对应原图。SAMPLE 是 mixed_building_probe 生成的受控住宅样本目录。

```bash
cargo +1.98.0 run --manifest-path scripts/eval/cad3d/Cargo.toml --bin contact -- "$SCENE" "$DEPTH" "$DWG"
cargo +1.98.0 build --manifest-path scripts/eval/polygonize/Cargo.toml
python3 scripts/eval/check_horizontal.py scripts/eval/polygonize/target/debug/cad-polygonize-eval "$SAMPLE"
cargo +1.98.0 run --manifest-path scripts/eval/cad3d/Cargo.toml --bin views -- "$SAMPLE/components.jsonl"
```

1. contact 按图纸哈希、场景行、文档、实例路径和句柄复核同一刚性变换下的直线和圆锥曲线。Curvo 用单位圆的齐次控制点映射到实际轴向，Parry 将曲线端点投影到有限线段。局部和世界坐标中两项残差均在原容差内才记为 within_tolerance。食堂图 74 对均符合，74 对局部端点距离都非零。第 696 分区一对端点距离约 2.68e-10 毫米，点到对方曲线约 1.07e-11 毫米。此证据不等于严格相交或共边，不能自动吸附。非刚性变换需要另行转换容差。
2. measure 的 --mixed-faces 报告在可求解分区附加 horizontal_replay。只对高度范围为单值的曲线按高度分别构面，缺失和非水平情况保留复核状态。主程序复用现有候选算法，独立的 geo-polygonize-core 试验按相同高度分组并启用 ErrorOnConflict。check_horizontal 逐截面检查上下表面、来源和孔洞，构面输出高度必须等于输入高度。台账与底标高加厚度之间的浮点差单列。
3. views 使用 pathfinding 的 Kuhn–Munkres 匹配，保留空选项，双向唯一且两视图标高一致才给候选。输入来自同一模型、已配准且完整的正投影范围，未读取独立剖面图。206 个截面只看位置能确认 29 个，另给底标高能确认 50 个。预先关联两视图的对照结果不能计入自动匹配。高度、扣孔和工程量均未回写。

2026 年 12 月 13 日对照结果。15 份公开 DWG 开关对照前后正式输出一致。748 个混合分区中，684 个有水平面结果，全部只有一个高度。其余 45 个超过分区上限，14 个同心间距低于精度，5 个输入缺失或经过重建。该批未覆盖真实错层重算。错层直线与圆弧使用合成反例验证。独立构面试验的 206 个住宅截面共核对 412 个上下表面、1,800 条边次，两个顶标高与台账差约 1.21e-17 米，构面输出保留输入高度。
