# CAD 文档编辑计划

目标是从一份已有 DWG 或 DXF 中选定单个模型空间对象，在新文件里提交变更，验证其余对象，保留原件。首个验收场景采用 examples/apartment.json 中的三个同名门实例。

## 架构约定

- Rust 持有唯一可写的原生 CadDocument。Scene IR 负责查询、渲染和算量，投影、裁剪和展开结果不能直接写回。
- CLI、MCP、Python 共享 Rust 命令。保留七个核心动词，创建、批注、编辑沿用 annotate。接口只转换参数。
- 文档编辑通过源版本、所属空间、实体类型和句柄定位。编辑单个 INSERT 只改放置点。墙洞、关联尺寸等专业规则归领域模块。
- 一个请求就是一次事务。先在隔离文档上执行，写临时文件，回读后校验，重新检查来源版本，最后发布到新路径。任何一步失败都丢弃本次工作。
- 公共写入层负责暂存、保真检查与发布策略。新建和编辑拒绝覆盖，批注保留已有写入约定。

## 本轮执行顺序与验收

- [x] 1. 拆分绘图协议、图元构造、文档组装和校验。提取通用写入层。用原创建及批注回归确认兼容。
- [x] 2. 建立文档、对象引用和事务。拒绝过期或不明确的目标、非法参数和无法安全处理的对象。
- [x] 3. 接入三端编辑入口。实现独立 INSERT 平移。保证失败时源文件和已有目标不变。
- [x] 4. 对 DWG 和 DXF 各移动一个实例 300 mm。核对其余实例、图块定义、图层、元数据、尺寸及面积，检查三端一致、失败回滚及并发发布。
- [x] 5. 运行项目门禁和回归，记录真实结果、复现命令和边界。提交分支供评审。

## 本地验收记录

2026-12-15 在调试构建上用 CLI、MCP 和 Python 分别编辑 DWG 与 DXF。样例三扇同名门中，仅将放置点为 (3900, 180) 的实例移到 (4200, 180)。其余 12 个实例、文字、图层统计、6 个尺寸和 AREA 外轮廓 72 m² 均保持一致。ezdxf 独立审计 DXF，未报告错误或修复。另测了 XDATA 保留、过期版本、批次失败、越界移动和并发写入同一路径。

局部渲染可见门弧与原墙体重叠。该样例用于验证独立实例定位，不能作为完成门墙改造的施工图。返回的 `readback_verified` 表示回读通过已实现的字段检查，不担保任意 CAD 扩展数据或设计约束。

对 15 张公开 DWG，各取首个模型空间顶层、无属性、非动态的本地图块，沿世界 X 轴平移一个图纸单位。7 张无候选，4 张写回并复查成功，3 张旧版图因回读属性或对象差异拒写，1 张含外参拒写。该抽查不能外推整库编辑成功率。自动化用例固定了 `blocks_and_tables`、AC1018 和外参图三个场景。（该抽查测的是 INSERT 平移，不是属性或文字改写；后者见下文 2026-12-19 复测。）

本地 Rust 主包通过 453 项、忽略 4 项，其余工作区通过 103 项。Python 绘图与写回专项通过 62 项，公开图纸、MCP 传输和架构回归通过 119 项。Node 通过 5 项。P2 架构和版本同步检查通过。本次未执行本地 Release 构建或完整 Python 测试矩阵。草稿 PR #20 依赖 #19，当前目标分支未触发主分支 CI。

在仓库根目录按[绘图指南](../examples/drawing.md)复现实例。以下命令使用已安装调试版 PyO3 的虚拟环境。

```sh
export RUSTUP_TOOLCHAIN=1.98.0
export CAD_BIN="$PWD/rust/cadpeek_rs/target/debug/maiyulao-cad"
export MAIYULAO_CAD_BIN="$CAD_BIN"
cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli
cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --workspace --exclude maiyulao-cad
.venv/bin/pytest -q tests/test_create_drawing.py tests/test_edit_drawing.py tests/test_writeback_fidelity.py tests/test_review_hardening_regressions.py tests/test_v10_convergence_gate.py
.venv/bin/pytest -q tests/test_public_15_dwg_gate.py tests/test_mcp_transport.py tests/test_architecture_governance.py
node --test tests/node_runtime.test.js
python3 scripts/ci/verify_architecture_gates.py --phase p2
python3 scripts/ci/sync_versions.py --check
```

## P1 和 P2

- [x] P1 在同一事务中支持移动、偏移复制、绕指定中心旋转、等比缩放和删除。用图元类型和原生句柄校验目标，图块还需原始块名。保留 move_insert。普通图元查询和图块查询均返回编辑所需的版本号。
- [x] P2 支持带孔实心填充、夹持样条、完整椭圆、纯文本多行文字、命名线性尺寸样式、纸空间布局与矩形视口。用原生 CAD 记录创建和回读，复用 acadrust 变换、文档和布局接口，使用 geo 校验填充边界。

按[详图示例](../examples/detail-sheet.json)生成 DWG 和 DXF 后，分别渲染 Model 与 Detail Sheet。两种格式在对应视图下预览字节一致。独立 DXF 审计未报告错误或修复。另用两张布局、三个用户视口检查投影。连续四次重新查询并编辑椭圆副本，验证复制、旋转、等比缩放及删除后的坐标和原图元保留。

用前述环境变量执行 `.venv/bin/pytest -q tests/test_native_drawing.py`。覆盖混合事务、格式回读、无效几何与回滚、样式和视口。可编辑对象限独立模型空间二维图元。尺寸和视口可新建，不作为变换目标。首版填充不支持图案或关联边界。

## P3

- [ ] 在领域层处理门墙联动和约束。每条规则须有明确关系证据、可预览的变更清单与验证条件。

## 2026-12-19 属性与文字改写保真复测

用 `scripts/eval/edit_fidelity_spike.py` 在 15 张公开 DWG 上逐图跑三个探针：整文件写回（加一个 POINT）、属性改写（首个带属性的顶层 INSERT，`set` 首个 tag 后回读）、TEXT 改写（首个顶层 TEXT，`set` 文字后回读）。属性与文字改写只统计有候选的图纸。

| 探针 | analyze（86f5ae4） | 本次（基于 e936ba2 的工作树） |
|---|---|---|
| 整文件写回 | 11/15 | 11/15 |
| 属性改写 | 0/4 | 0/4 |
| TEXT 改写 | 4/7 | 4/7 |

两次结果一致。本次使用调试构建，二进制 SHA-256 前缀 `4863abc44ad1513b`。结果写到本地 `.oracle_eval/edit_fidelity_spike/spike.json`，不提交。拒写原因如下：

- 整文件写回：3 张旧版图（`sample_AC1014/1015/1018`）报 `LOSSY_WRITE_REFUSED entity_attributes`，1 张外参图拒写。AC1014 另报一处 `entity_properties`。
- 属性改写：3 张旧版图在整文件写回阶段被拒；`blocks_and_tables` 的 121 个候选都是动态块，按策略拒绝。
- TEXT 改写：3 张旧版图的首个顶层 TEXT 带受保护扩展字典，按策略拒绝。这些图即使通过该检查，也会在整文件写回阶段被拒。

属性改写失败来自三层拦截，不是属性操作本身。第一层是上游旧版多行 ATTRIB 写入缺口：acadrust 读取 R2018 以前的图纸时，把多行属性合并为带内嵌 MTEXT 的单个属性，写回同版本后 `is_multiline`、`mtext_flag` 和内嵌 MTEXT 丢失，`ATTRIB 79D` 与 `ATTDEF 796` 均如此。第二层是动态块与匿名块策略，第三层是带扩展字典的属性策略。公开语料中没有 R2018 及以后版本的静态属性 INSERT，因此属性操作在真实 DWG 上既未被证实，也未被证伪。

按该 spike 自身的门槛，F-005（verified edits）降为 SHOULD。

已提交上游 issue：https://github.com/hakanaktt/acadrust/issues/1525 。issue 列出 3 张 ACadSharp 公开样例往返前后的字段差异、复现程序和可能相关的代码位置，根因判断留给上游。

在仓库根目录复现：

```sh
.venv/bin/python scripts/eval/edit_fidelity_spike.py --cli rust/cadpeek_rs/target/debug/maiyulao-cad
```

## 局部移动关联填充边界

在模型空间用 `move` 平移部分支撑直线时，编辑器会按原边界逐圈匹配支撑对象，按有限线段重新求交。支持由直线组成的简单多边形、多圈边界和共享支撑线。只有一条圆边界时，移动该圆会更新轮廓，保留原种子点和图案原点。多个完整圆构成的填充会检查移动前后的包含关系。同一个圆可以同时作为一个填充的外圈和另一个填充的内孔。

对直线环，编辑器复用 `geo-polygonize-core` 对有限支撑线求交并构面，按支撑 ID 恢复顶点顺序。支撑线可以伸出交点。缺口、多余面、边界自交或内外包含关系改变都会拒绝写出。

对一个平移圆和固定直线链共同确定的拾取区域，编辑器复用捕捉与修剪的线圆求交，使用 CavalierContours 判断自交和拾取点绕数。每环须有一个连续圆弧区间、至少两条直线和一个唯一内点。允许大于半圆的弧分段存储，保持方向及圆弧几何。相切、候选区域不唯一、支撑缺失或需要增删环时拒绝。对于互不接触、互不嵌套的独立整圆拾取环，只有失去归属的种子点随所属圆平移，其他仍有效的点保留原坐标。

两线角度标注的文字框也能构成填充内环。若标注关联到同一条单段轻量多段线的两端，且显示块独占，可在同一事务中等量平移标注与所有边界。私有显示块、文字框、填充和双向引用一并验证。局部移动标注、旋转和重新排版超出该操作范围。

### 单边移动会造成开环时

默认操作保留联动。若移动单边后无法闭合，可把全部边界放在同一笔事务中等量移动。若只需要移动一条直线并让填充停在原处，可以显式解除填充的全部关联。

```js
const edit = cad.open("source.dwg").beginEdit();
edit.move("1A2", 12, -7, { on_association: "detach" });
return edit.commit("out.dwg", { allow_lossy: false });
```

这项选择会立即解除整个填充的联动，即使单边移动本来可以闭合。仅支持严格 DWG 事务中的一次独立直线移动。填充的轮廓、种子点和图案基点保留原值。存在共享支撑、已标记的开环、非共面或无法核验的关联时拒绝写出。可用 `dry_run: true` 预演并查看 `detached_association`。重新建立关联需要另行处理。

## 关联标注的字体对照

默认沿用原标注的文字垂直间距。需要复现指定 CAD 环境的字体替换时，可在运行编辑命令的进程中设置 `MAIYULAO_DIMENSION_FONTS`。值为 JSON 对象，键为图中 STYLE 的完整 TrueType 字族名（区分大小写），值为已确认的实际字体文件绝对路径。例如在 Linux 上可使用以下配置。

```bash
export MAIYULAO_DIMENSION_FONTS='{"Example CAD Family":"/opt/fonts/Example.ttf"}'
```

此选项只用于支撑线移动后需要重新排版的线性、对齐标注。对上置居中的单行十进制数字，根据指定字体中大写 A 和数字的字形边界更新显示块 MTEXT 的宽高，按缩放后的 DIMGAP 和半个实测字高设置文字中心。图纸里的字体定义保持原值。手工覆盖的文字、SHX 字体、缺字、无效映射或原间距与已存文字高度不符时，仍保留原间距。普通渲染用的 `MAIYULAO_CAD_FONT` 不控制编辑排版。

## 显式删除关联支撑对象

普通 `delete` 会拒绝删除受保护的支撑对象。若要保留当前标注或填充的外观，并明确解除其关联，可在严格 DWG 编辑中单独提交一次删除。

```js
const edit = cad.open("source.dwg").beginEdit();
edit.delete("1A2", { on_association: "detach" });
return edit.commit("out.dwg", { allow_lossy: false });
```

请将 `1A2` 替换为支撑对象句柄。支持独立标注的唯一支撑线，或双向引用完整且不与其他填充共用的边界。标注会移除专用关联记录和空出的扩展字典。填充保留全部路径及图案，并解除所有边界与填充之间的关联，后续移动其他边界时填充保持原状。

提交结果的 `detached_association` 列出保留对象句柄、类型及移除的记录句柄。若保留对象、其他边界或关联记录已受保护，整笔事务拒绝写出。可以先传 `dry_run: true` 核对影响。
