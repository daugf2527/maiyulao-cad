# CAD 核心改造与验收记录

起点为 `main` 的 `1772e16`，版本 11.1.0，按实际合入和验收顺序追加。每节列出改动、验证与剩余边界。公开测试只含许可明确的夹具或自造最小图，内部语料只记录汇总。

## A00 · 构建身份与回归分母（2026-12-12）

- `build.rs` 自动发现同级 Rust 子包的清单、构建脚本和源码。实际构建输出已包含 `cad-kernel/src/curves.rs`。原调试构建为 `1772e167cff1-eef9ff9137f28e87`，本阶段为 `1772e167cff1-27bca372b1bf86ff`。锁文件 SHA-256 为 `125a261ec6c3e5a1936def959534922b36f73959c5654583e8a0471df4e0c98a`。
- [定向回归](../scripts/eval/refactor_gate.py) 按参数指定候选程序，基线仅 G00 通过。G01–G09 覆盖窄节点、几何变更、投影、闭合和局部量算，P01 检查 PDF 语法和标题，D01 检查目录范围，X01 在同一 MCP 进程改外参。初次复跑原版和本阶段都为 1/13。异常不能作为预期的数值失败。修复一项就从 `KNOWN_FAILURES` 删除该项。发布验收使用默认严格模式。
- L2 取消公开图尺寸过滤并核对完整名单。使用 1、16、4 计算线程分别运行 inspect、query、measure、audit，15/15 份四项输出均逐字节一致。私有清单漏文件或为空直接报错。
- T5 快速模式解析真值 5/5，最大相对误差 3.12×10⁻¹²。15/15 公开图的三个入口净面积一致。独立实图真值在快速模式明确跳过，完整模式需要非零面积和长度对比分母及无独立读取错误。跨入口一致性不能证明三个入口都算对。没有刷新公开快照。

从仓库根目录复跑，测试侧需要 Python、ezdxf、pikepdf 和现有评估依赖。Rust 运行时无需这些 Python 包。

```bash
cargo +1.98.0 build --manifest-path rust/cadpeek_rs/Cargo.toml --locked --offline --no-default-features --features cli --bin maiyulao-cad
export CAD_BIN="$PWD/rust/cadpeek_rs/target/debug/maiyulao-cad"
"$CAD_BIN" --version
python3 scripts/eval/refactor_gate.py "$CAD_BIN"
python3 scripts/eval/ci_gate.py
```

如需回查历史结果，使用固定的基线程序单独运行同一批用例，保留各个失败编号。不要把旧数值写成新的真值。

## A02 第一阶段 · 文档版本与外参保守路径

- 文档和场景共用 `cache_version.rs` 的版本检查与同键等待。先取条目快照，释放全局锁后再读文件。仅在 Unix 高精度变更时间等元数据未变时复用指纹，设置 `CADPEEK_VERIFY_CONTENT=1` 可强制流式核对全部内容。变动时至多尝试三轮。清缓存递增代次，防止之前的请求回填。零预算拒绝的新对象和旧条目一起移出锁外释放。
- 先让带外参的场景绕过跨请求缓存。构建 `546e1c394a15ac82` 的 X01 从旧结果 10 正确变为 222，热请求与新进程一致。同长度改写再恢复原修改时间，圆半径从 100 变为 200，再只改时间仍为 200。加入实体、插入块、视口、图纸空间的取消检查后，Rust 的 6 项缓存测试通过。零预算测试逐项检查退出缓存的 c、b 及未准入的 z。
- 该阶段集成回归通过 7/13，移除 G04–07、P01 和 X01 的已知失败豁免。细节见[几何](refactor_geometry.md)、[PDF](refactor_pdf.md)和[运行时](refactor_runtime.md)。其余六项继续作为独立失败跟踪。

## A02 第二阶段 · 外参依赖复核

场景缓存现在只保存解析决策、路径和版本，外参文档随构建释放。命中前在全局锁外重放原有解析顺序，复核子图内容、路径和缺失项。主图版本由文档加载返回。解析失败的外参不进入场景缓存。可用 `CADPEEK_XREF_CACHE=0` 单独停用带外参的场景复用。

构建 `0b1665a07c7488e6` 下，默认复用、强制内容核对和关闭外参复用三种配置各跑 10 次连续 MCP 查询。X01 全过，涵盖直接编辑、二级外参缺失后补齐、根目录优先、等长改写恢复修改时间、删除后回退、允许与限制访问交替。另有 4 项 Rust 外参测试通过。此处只验证了请求之间的编辑，多文件写入过程中仍无法保证文件系统事务快照。

## B11 · 目录选择与图签

CLI 和 MCP 的目录检查共用同一份选中清单，逐张复用当前文档提取项目图摘要。目录审计与显式 DST 入口也改为逐图释放。图号、图名缺证据时留空，重复图号不自动关联。搜索和目录构建传递规则、取消及外参策略。输出目录位于输入目录内时跳过该子树。

构建 `9f04de735ce086ef` 的 D01 从 1/13/1 变为 1/1/1（总文件、项目图、成功）。递归对照含两张同名图、一个空文件及输出目录旧图，录入 15 份、14 张成功建图、1 个明确失败。6 项项目图集成测试和新增的无标签、歧义目标测试通过。项目图按每个选中文件统计，显式 DST 仍按图集入口读取。搜索记录仍需在序列化前保留，后续按批次写入。

同轮集成 G00–07 均通过，移除 G01–03 的失败豁免。

## R12 · 跨视口曲面与定向门禁

构建 `dfa24aec4d38f8f0` 对 8 个曲面的慢图做同程序开关对照。自动布局 Layout1 有 5 个视口。开启时展开 8 次、复用 32 次，一次性保存 5,662 条线或三维折线，估计占用 2.42 MiB。关闭时展开 40 次。带坐标全量查询 1,976 条的 JSON 逐字节一致。关闭和开启分别耗时 39.15 秒和 9.31 秒，峰值 RSS 分别为 259,976 和 249,140 KiB。单次 debug 对照受并发构建影响。量算输出逐字节一致，仍报告 `degraded` 与 `loops_incomplete`，量算路径两次均只展开 8 次，没有复用收益。

默认每次分析场景构建预算 16 MiB，可用 `CADPEEK_SURFACE_CACHE_MB=0` 关闭。使用本次构建中不可变的实体身份，跨文档同句柄不冲突。仅缓存成功且未触及上限的三维线段和折线，其他类型走原始路径。独立投影、闭合与预算不足单测通过。此预算约束保留的几何，不保证上游展开过程的临时内存。

构建 `3657083b8e45563a` 通过全部 13 项定向回归。移除过渡期已知失败清单和 CI 豁免。

## B10 · 一次读取、按布局检查和字段投影

CLI、MCP 单图和多布局改为共用 `inspect_for_output`，图框检测借用检查结果。仅在需要图框或实体行时保留行数据。常用字段组合直接序列化指定项和必要的计数、截断标志。插件只复制所读字段。本文所说的裁剪针对实体行和输出序列化，文字、表格等相互依赖的分析步骤仍执行。

公开 AC1018 样本的追踪表明 CLI 与 MCP 的 4 个布局各只做 4 次主提取。单布局普通、关闭旋转并包含遮挡、完整输出三组中，选取的 24 个字段与对应完整输出相等。

## B12 · 文字锚点、原生表格与翻页

排序保留全精度，输出才舍入。两个入口共用形位公差展示、属性对齐点和坐标比较，取消按舍入坐标合并外参文字。原生表格复用已有的合并单元格布局，考虑实际行高、列宽、流向、旋转和合并范围，读入时先检查稀疏表格的展开上限。

构建 `ce29a7b5c6f31d66` 在公开 15 张图上逐页取 37 条，逐项核对句柄、文字和顺序，和单次查询、完整检查全部一致。单独修正 ATTRIB 后仍有一图在第 207 条出错，原因是检查入口均分表格行列。两库按大小各抽 12 张，表格改动前一版文字顺序 24/24 一致，最小跨行业图 PDF 导出失败单独追踪。固定版本文件的翻页已验，翻页之间编辑原图仍需调用方重新查询。

## R10 · 工作内存准入与瓦片任务

新增进程共享的 `CADPEEK_WORKING_SET_MB`，默认 2048 MiB，零表示不接受正额度的任务。读取、场景、检查、位图、图像解码和瓦片按阶段尝试领用，到作用域结束归还，额度不足立即返回错误。Linux 同时取地址空间剩余量、当前 cgroup v2 及祖先剩余量、系统可用内存的保守值，缺失的数据源跳过。有限地址空间下 DWG 加计虚拟映射。CLI 在地址空间不超过 768 MiB 且未指定线程数时默认使用一个 Rayon 线程。瓦片任务继承请求上下文，每批图元和写文件前复核取消，已写入的瓦片不自动回滚。

旧版公开 canteen.dwg 在 160、256、512 MiB 地址空间限制下检查均 SIGABRT。第一版检查提前拒绝了大图，但 160 MiB 下线程池也可能初始化失败。调整线程后每档跑 3 轮，doctor 9/9 正常，inspect 9/9 返回 RESOURCE_LIMIT，未触发信号。此处按阶段估算并发工作量，缓存、上游临时分配、已被调用方持有的结果各有独立生命周期，不能当作整个进程的硬内存上限。

另核实 B12 的最小样本只有 35 字节，ENTITIES 段为空，5 个构建都拒绝导出空 PDF，原目标未变。公开分页合计核对 936 条。

## V00 第一阶段 · 远端整合与同版本集成验收（2026-12-12）

- **分支与远端整合**：从 `1772e16` 切出 `refactor/phase1-integration-baseline`（本地保留检查点 `5fc3677`，暂不推送），拉取并合并 `origin/main`（`3fc5622`，含 `c41993f` 跨平台修复、`419ee06` v11.1.0 校验和同步与 `3fc5622` macOS CI 并行化），形成首个冻结集成基线 `97c0a70`。公开仓库卫生检查通过（无个人路径或私有标识）。
- **统一构建身份**：Rust 源码哈希 `src_hash = 0938f052f06f8c120f7777163fe6a6002f97c1da3ba32156da15be7e58f6c764`（`Cargo.lock` SHA-256 `4bedbfa9dda141be0da4a626b0d7e0eafdc09a5638f2fffc90b15ce6989e7bf2`），调试版 CLI 与 editable PyO3（`src/cadpeek/_rust_core.abi3.so`）在同一构建指纹 `97c0a70a26da-0938f052f06f8c12` 下逐字节对齐；全量验证均通过 `MAIYULAO_CAD_BIN` / `CAD_BIN` / `CADPEEK_CLI_BIN` + `PATH` 显式指向当前调试版 CLI，避免误用旧版 release 二进制。
- **初跑暴露并修复的 4 项集成测试/门禁缺陷**（未改动 `rust/` 源码，未刷新任何旧快照）：
  1. `tests/test_build_consistency.py` 未同步 A00 `build.rs` 对 `rust/crates/*`（含 `cad-kernel` 及子包 `build.rs`）的动态哈希采集，且仅读取 `CADPEEK_CLI_BIN`。已同步采集规则与环境变量优先级。
  2. `scripts/ci/verify_architecture_gates.py` 的 `VENDOR_RE` 缺少词边界，将 `batch_frames.rs` 中的 `"CADPEEK_BATCH_THREADS"` 误判为 `TCH_` 厂商前缀。已收紧为 `(?<![A-Za-z0-9])(?:TCH_|TIANZHENG|TARCH|AECC_)`。
  3. `tests/test_v10_convergence_gate.py` 对并发 MCP 批量请求的响应按数组下标 `resps[1]` 取值，在合法 JSON-RPC 2.0 乱序返回 `[1, 3, 2]` 时触发 `KeyError`。已改为按 `id` 映射匹配。
  4. `tests/test_v5_plan_gates.py`、`test_v6_master_gate.py`、`test_v702_agent_native.py`、`test_v710_polish.py`、`test_rust_v6_standalone.py` 硬编码 `target/release/maiyulao-cad`，导致 `test_v5_plan_gates.py` Case 8 实测命中旧版 release（`78.4137`）失败，而当前构建实测 `78.5083`（相对误差 `0.04% <= 0.1%`）通过。已统一优先读取环境变量（debug 构建跳过 `<25 MB` 体积断言，仍强制检查 `ldd` 零 Python 依赖）。
- **同版本验证汇总**（`src_hash = 0938f052f06f8c12...`）：
  - Rust 主包 + 5 个同级 crate：`cargo +1.98.0 test --locked --no-default-features --features cli` 与 `-p cad-kernel -p cad-plugin-api -p cad-enablers -p cad-standards -p cad-sidecar` 共 **310 passed, 0 failed, 0 ignored**（主包 lib 216 + bin 10、`cad-enablers` 16、`cad-kernel` 13、`cad-plugin-api` 22、`cad-sidecar` 27、`cad-standards` 6）。
  - 架构与版本门禁：`verify_architecture_gates.py --phase p2` **0 violations**；`sync_versions.py --check` **Tier-A 14 manifests == 11.1.0, Tier-B 5 assets == v11.1.0**。
  - Node 运行时：`node -c` 全部通过，`node --test tests/node_runtime.test.js` **5/5 passed**。
  - 定向回归：`python3 scripts/eval/refactor_gate.py "$MAIYULAO_CAD_BIN"` **13/13 passed**（注：`.venv` 暂缺 `pikepdf`，P01 需由含 `pikepdf` 的 Python 环境执行，已在 `.github/workflows/ci.yml` 中补齐依赖）。
  - 公开评估门禁：`.venv/bin/python scripts/eval/ci_gate.py` **全项通过**（L1a 20/20、L1b 21+5、L2 15/15 跨 1/16/4 线程逐字节一致、INV 5/5、T4 P=1.0/R=1.0/dual_switch=0、T5 解析 5/5 最大相对误差 `3.12e-12` + 15/15 守恒、T6 P=1.0/R=1.0/fp=0、L3 58/60=96.67%）。
  - Python/PyO3 全量测试：非 `needs_local_fixture` 286/286 passed（1 skipped：`test_v710_polish.py` 可选 `CADPEEK_TEST_CJK_DWG` 未设）；`needs_local_fixture` 3/3 passed；合计 **289 passed, 0 failed, 1 skipped**。
  - 遗留边界（留待后续阶段）：Release LTO 构建与 `<= 23 MiB` 体积验收、Windows/macOS 跨平台 CI 仍待 GitHub Actions；独立实图真值（T5 完整模式）、XDATA 1005 写回保真（第二阶段）和 13 张高峰图内存归因（第三阶段）尚未开始。

## C10 第二阶段 · 写回保真与严格无损契约（2026-12-12）

- **XDATA 1005 根因定位**：`title_block-iso.dwg` 实体 `0x2103` 的 `AcDbBlockRepETag` 句柄 `0x54B` 为源图已悬空句柄（501 条记录 0 跳过，库内无 `0x54B`）；上游 `acadrust::DxfWriter` 为满足 CAD `AUDIT` 将悬空 `1005` 归零为 `0`，而 `DwgWriter` 原样保留 8 字节句柄；全部 350/351 活跃 `1005` 句柄在三条格式路径均无损保留。
- **回读与无损契约增强**：
  - `writeback_differences` 增补图层属性（冻结/关闭/锁定/可打印/颜色/透明度）、非缓存数据库对象留存（检出 `sample_AC1014`/`AC1015` DWG 省略 `Dictionary`/`MultiLeaderStyle`/`TableStyle` 与 `new-office-layout-with-xref` DXF 省略 `Unknown(3364)`）、内联 `ATTRIB` 与 `object_xdata` 检查（放行图层 `AcCmTransparency` 的 `0 -> OPAQUE(0x020000FF)` 等价规范化）、以及 `xdata_dangling_handle_zeroed` / `xdata_live_handle_lost` 分类；DXF 接入 `proxy_format_substitutions()`，ASCII 批注保持 `< AC1021` 源版本不强制升级。
  - CLI / MCP / PyO3 / `command_spec` 统一新增 `--strict-lossless`（`strict_lossless`），任意格式路径检出损失均在落盘前返回 `LOSSY_WRITE_REFUSED` 且保持原目标完整。
- **验收证据**：新增 4 项 Rust 单测（`health_annotate` 16/16）与 `tests/test_writeback_fidelity.py`（CLI / MCP / PyO3 + 15 张公开图 4 档矩阵与二次写回 + 并发同目标），细节见[批注写回](refactor_writeback.md)。

## R10 / R11 第三阶段 · 内存归因、共享对象计费与并发压测（2026-12-12）

- **高峰图与小文件高膨胀逐段归因**：定位矢量 PDF 导出在 `pdf_export/layers.rs::adapt_page` 解码 `lopdf` DOM 造成约 80–100× 瞬时膨胀（`H01` 2,340.7 MiB、`X01` 1,961.4 MiB），以及小文件高膨胀图 `H03`（7.99 MiB 在内存占 ~493 MiB）估重偏低。将 OCG 分配前预算校准为 `96×` 内容流大小后，`H01` PDF 峰值降至 **1,132.2 MiB（-51.6%，39.9s → 11.37s）**，`X01` 降至 **637.8 MiB（-67.5%，15.21s）**，均诚实退回平面矢量 PDF 并标记 `pdf_layers_unavailable`；`doc_loader::estimate_doc_bytes_for_doc` 升级为结构深度累加估算。
- **共享对象最后引用计费与预算补齐**：`memory_budget.rs` 引入 `SHARED_LIVE` + 统一 `TOTAL_RESERVED` + 自有租约 `Lease`（仅在最后一份 `Arc` 引用释放时归还额度，阻塞时单次无重入驱逐空闲缓存重试）；`scene_ir.rs` 延迟视图改为 `LeasedAllLoops` / `LeasedCanonical` 并在分配前申请额度；补齐 `diff` 双图、`annotate` 克隆编码及 `pdf_export` 临时副本/校验/OCG 预算。
- **解码取消实测与压测**：`X01` 实测 `MCP_WORKERS>=2`（默认多工）取消后小图等待 **104.2 ms**（相对单工 3,857.6 ms 快 37×），保留进程内多工以保热缓存，硬抢占走 CLI/Node 子进程（7.6 ms SIGKILL）。新增 `tests/test_runtime_stress.py` 覆盖三档 `RLIMIT_AS`（9/9）、1/2/4 线程矩阵（72/72）与 100 轮冷暖/清缓存/取消/断管/并发写混合压测，细节见[运行时](refactor_runtime.md)。

## G14 / B12 第四阶段 · 几何边界精度、闭环透传与分页版本检测（2026-12-12）

- **已知慢图（5 视口 8 曲面）修复**：定位 `loops_incomplete` 源于 8 个 3D 曲面展开 71,380–88,021 条高重叠线段触及 `max_total_splits = 1,500,000`；修复并行 `atomic_splits` 导致降级消息不确定的竞态（改为确定性 `split_limit`），并修复 `Layout1` 顶层未透传视口/并集 `loops_incomplete` 与 `degraded_reasons` 的缺陷。
- **样条断点渲染与 DXF 预检修复**：`rich_ir/normalize.rs`（`Spline`/`Helix`）与 `explode_bridge.rs` 改用 `curves::trace_spline` 分支绘制，修复完整重节点处样条从 PNG/PDF 消失且零桥接线；`doc_loader.rs` 精准豁免 AutoCAD `ACDBASSOCPERSSUBENTMANAGER`（`10^9`）与 `ACDBASSOC*DEPENDENCY`（`i32::MAX`）合法哨兵，保留恶意计数炸弹拦截。
- **翻页版本检测与 `BOTTOM_LEFT` 锚点收敛**：`query` CLI（`--snapshot-version`）与 MCP（`snapshot_version`）落地内容指纹校验，检出翻页中途等长编辑 + 恢复 `mtime` 并返回 `INPUT_CHANGED`；`scene_ir::visit_text` 统一复用 `text_decode::text_anchor_ocs`（升级 3D `ocs_to_wcs_xy`）消除 `Left+Bottom` 排序分歧。
- **验证证据**：新增 `tests/test_geometry_and_pagination_phase4.py`（6/6，覆盖断点样条渲染、跨层 4 级曲线孔岛、镜像弯曲块雅可比、凹 L 形视口裁剪、翻页 `snapshot_version` 与 `BOTTOM_LEFT` 排序）；T5 解析真值 5/5（`3.12e-12`）+ 公开 15 图 15/15 + 分层 24 图（12 跨行业 + 12 国内，108 页 1,879 条文字）**24/24 一致**，细节见[几何](refactor_geometry.md)。

## C10 / C11 第五阶段 · 插件边界、领域解耦与上游复用（2026-12-12）

- **`doc_loader` 与 `v7_bridge` 领域解耦**：`doc_loader.rs` 改为通过 `DocProbeDomainHooks`（`lib.rs::ensure_domain_hooks_registered()` 注入）调用行业标记与类名识别，正式纳入 `verify_architecture_gates.py` 的 `PURE_KERNEL_NO_DOMAINS`；`v7_bridge.rs` 移除硬编码 `TCH_`/`AEC_`/`AECC_` 过滤改用 `default_enabler_registry().lookup`，纳入 `STRICT_ZERO_VENDOR_KERNEL`。
- **`cad-enablers` 插件边界加固**：`EnablerRegistry` 新增 `lookup_all` 与 `matched_enabler_ids` 显式上报重叠优先级冲突与胜出者；`decode_document_custom_entities` 经上游 `CheckedProxyGraphics` 提取可用代理图元（显式剔除 `Extents` 占位外框），补齐 `source`/`geometry_status`/`usable_primitives`/`has_proxy_graphics`/`overlap_enablers`/`warnings` 与 `unmatched_total`/`unmatched_samples`，四个 enabler 在无原生图元且无代理图形时统一输出 `metadata_only` 警告；附加 Map 3D `ObjectData` 在重叠实体上不再静默丢弃。
- **代理外框零面积守恒与重复逻辑收敛**：新增 Rust 单测与 `tests/test_enablers_and_decoupling_phase5.py` 验证仅 `Extents` 外框、闭合 AcGi `Polygon` 代理与 `TCH_WALL` 自定义实体在 `measure`/`loops`/`audit` 均不污染净面积；`AcadArchEnabler`/`Civil3dEnabler` 优先接入上游 `arch::kind_of`/`civil::kind_of`，收敛 `domains/tarch.rs` 与 `scene_ir.rs` 重复实现，记录 BigFont/NURBS/CSV 三项保留手写实现的上游缺口与替换条件，细节见[插件与复用](refactor_plugins_and_reuse.md)。

## V06 第六阶段 · 输出一致性、目录清单校验与冻结候选全库重扫（2026-12-12）

- **目录三文件代次与清单校验**：`batch_frames.rs` 在 `catalog.json` 中写入 `CatalogIntegrityManifest`（`generation_id`、`build_id`、`catalog_search.jsonl` 与 `catalog_summary.csv` 的字节数与 128 位 XXH3 校验），并在 `search_catalog_rs` 读取目录时强制校验，检出跨进程混写或等长篡改即报 `CatalogIntegrityError`（Rust `batch_frames` 11/11 + `tests/test_catalog_manifest_and_outputs_phase6.py` 2/2），详见[目录](refactor_catalog.md)。
- **31 张分层图纸四通道输出对拍**：15 公开 + 8 跨行业 + 8 国内开发集，除 1 张零几何空图（`ACadSharp_geoloc.dwg`）按预期返回 PDF `EMPTY_DRAWING` 外，**30/30 非空图纸** PNG/SVG/PDF/Tiles 全部生成且 `inspect/png/svg/pdf` `bbox` 守恒一致，30/30 PDF 经 `pikepdf(attempt_recovery=False)` 严格检查 **0 语法警告**，详见[排版与 PDF](refactor_pdf.md)。
- **冻结候选全库重扫**（构建 `21cc2b72304d-0fe48ab068f542ee`，独立进程 `inspect --json`，`RAYON_NUM_THREADS=1`，`RLIMIT_AS=3 GiB`，总耗时 344.68 s，SHA-256 去重后 1,872 份唯一内容零重复）：
  - 跨行业：1,050/1,050 成功，0 崩溃 0 超时，降级 660，RSS P50=54.8 / P95=73.9 / P99=137.6 / Max=612.7 MiB（>256 MiB 5 张），缺 SHX 633（有文字 411 / 0 文字仅样式表 222）。
  - 国内全部：822 份（820 成功、1 空文件、1 受控 `RESOURCE_LIMIT`——39.26 MiB 极大图触发 3 GiB `SHARED_LIVE` 工作区保护），0 崩溃 0 超时，降级 68，RSS P50=65.7 / P95=127.5 / P99=186.5 / Max=1,080.0 MiB（>256 MiB 6 张），缺 SHX 50（50/0）。
  - ↳ 国内开发集（`dev_disjoint`）：572 份（570 成功、1 空文件、1 受控 `RESOURCE_LIMIT`），Max=1,080.0 MiB。
  - ↳ 国内留出集（`holdout_disjoint`）：**250/250（100%）成功**，0 崩溃 0 超时，降级 20，RSS P50=63.8 / P95=99.3 / P99=121.4 / Max=291.3 MiB（>256 MiB 1 张），缺 SHX 17（17/0）。
  - 合计（1,872 唯一内容）：**1,870 成功、1 空文件、1 受控 `RESOURCE_LIMIT`、0 崩溃、0 超时**，本次独立进程 `inspect --json` 观测到单进程最大 RSS 为 **1,080.0 MiB**。
  - **口径说明（禁止跨动作/跨分母直比）**：本轮扫描动作是独立进程 `inspect --json`，语料来自去重清单并集（`cross_industry` 1,050 + `corpus_all` 822 = **1,872 份唯一内容**），且 1 张 39.26 MiB 极大图在 3 GiB `RLIMIT_AS` 下被 `SHARED_LIVE` 预算受控拒绝；而早期 1,240.1 MiB 来自直接扫描磁盘目录（1,937 条路径，其中国内目录 887 条比 `corpus_all` 多 65 条路径：58 条内容重复 + 7 份清单外文件，去重后共 1,879 份唯一内容）的建场景探针。由于动作、分母和极大图是否放行均不同，**不能据此宣称全库峰值下降了 12.9%**。
- **保留待验边界（诚实标注）**：Release LTO `<= 23 MiB` 体积门禁、Windows/macOS 跨平台构建与进程树回收、PyO3 Release wheel 与 `npm pack` 跨平台测试需在推送分支后由 `.github/workflows/ci.yml` 与 `release.yml` 异步验收；外部 AutoCAD / Accore 渲染逐字对照、像素级四后端渲染视觉对照与本地缺失 `shapely` 环境的 T5 第三方实图面积对照保留待验状态。

## R12 质量审查加固轮 · 决策收敛、数据可信度与 CI 兼容（2026-12-12）

针对独立代码质量审查复现的 5 个缺陷、3 处内存/并发隐患、插件三维模型及上游最新 stable Rust 弃用编译错误，完成集中收敛修复：

1. **P0 · 写回发布门禁集中化（`health_annotate.rs`）**：引入统一的 `enforce_writeback_publication_gate`，在 `publish_annotation` 替换目标文件之前集中对所有 `degraded_reasons` 与 `readback_issues` 做一次发布裁决。开启 `--strict-lossless` 时，跨目录写回导致相对 XREF 失效（`writeback_xref_resolution_changed`）及任意其他保真降级均在落盘前统一返回 `LOSSY_WRITE_REFUSED`，原目标文件零覆写；并新增取消写回不污染原目标的单测。
2. **P0 · 统一面积确定性语义（`AreaCertainty`）、输入完整性与曲线布尔精度（`scene_ir.rs` / `dimensions_scale.rs` / `measure_search.rs` / `topology.rs` / `csv_export.rs`）**：
   - 内核引入五态 `AreaCertainty`（`exact` / `approximate` / `partial` / `lower_bound` / `unavailable`）及单调格合并 `AreaCertainty::combine`（最弱支配），统一贯通所有 JSON 接口（`measure`、`measure --loops`、`audit`、`by_layer` 与 PaperSpace `paper`/`viewports`/`model_visible_union`），禁止输出层重新推导精度；`layers.csv` 保持 4 列向后兼容并在降级时留空 `""`（不区分 `exact` 与 `approximate`）。
   - 输入完整性统一进内核：`NormalizedScene` 统计活跃外参块缺失数 `missing_xrefs_count`，连同场景截断、块深度截断、样条求值失败及文档级 `dwg_skipped_unknown_objects`/`xref_blocked_by_sandbox` 统一触发净面积降级（`total_net_area = null`、`total_net_area_lower_bound = null`、`by_layer[*].closed_area = null`、`layers.csv` 留空、`area_certainty = partial | unavailable`），杜绝普通外参缺失或损坏样条孔洞误报精确净面积。
   - 计算精度与几何等价性由实际计算路径决定：`SceneEntity::curve_segments` 为闭合 bulge 多段线（`LWPOLYLINE`/`POLYLINE2D`）保留精确圆弧段（`PolyCurveSeg::Arc(ProjectedArc)`），在 `union_area_of_level` 中与原生 `CIRCLE`/`ELLIPSE` 共用同一 `AREA_REL_ERROR = 8e-7` 误差界动态离散（消除原生圆 vs 2/4/8 段圆弧多段线 4,000× 布尔精度差距）；真实经过离散化近似的计算一律标记 `approximate`，仅纯直线多边形或孤立解析圆/椭圆标 `exact`。
   - 场景依赖作用域与派生面积字段统一清理：区分文档级块表声明与当前布局实际依赖（`append_scene_doc_degraded_reasons`），未插入的孤儿沙箱外参不再误伤当前布局面积；凡实际缺失或文档跳过导致净面积为 `null` 时，同步清空 `total_closed_area`、`total_net_area_m2`、`total_net_area_m2_declared`、`header_insunits_area_m2`、`scale_zones` 及 `by_layer[*].closed_area`。
3. **P1 · 分页快照覆盖外参依赖（`fidelity_ext.rs` / `scene_ir.rs` / `cache_version.rs`）**：复用场景缓存的 `XrefDependencies` 生成统一 `snapshot_token`（覆盖主图版本、递归外参内容、缺失外参与激活的 `XrefSandboxPolicy`），并接入 `drawing_snapshot_version`。主图未变而仅编辑任一挂接外参时，CLI 与 MCP 携带旧 `snapshot_version` 翻页均明确拒绝并返回 `INPUT_CHANGED`。
4. **P1/P2 · 目录读取消除原子替换与原地改写竞态 + 多字节校验值防 panic（`batch_frames.rs`）**：
   - 新增 `open_verified_catalog_source`：`<= 64 MiB` 索引在预算保护下一次性读入并校验为不可变内存快照（彻底免疫原子替换与同 inode 原地改写）；`> 64 MiB` 索引经 `VerifyingStreamReader` 在扫描结束时复核实际读取字节的 XXH3-128，若扫描期间发生原地篡改立即丢弃结果并报 `CatalogIntegrityError`。
   - 新增 `validate_hex_digest` 校验 `xxh3_128` 必须为 32 位 ASCII 十六进制字符，并将错误摘要截断改为按字符边界切片（`chars().take(12)`），彻底根除损坏多字节 UTF-8 清单触发 Rust panic（退出码 101）。
5. **内存/并发四处隐患收敛（`scene_ir.rs` / `bin/cadpeek_rs.rs`）**：
   - `canonical_scene()` 申请预算失败时返回诚实的空降级 `CanonicalScene`（含 `ResourceLimitExceeded`），不再回退到无预算完整构建 + `Lease::zero()`。
   - 为每个 `NormalizedScene` 增设单飞互斥锁（`loops_init_lock`、`canonical_init_lock`），合并并发线程对同一场景昂贵闭环/规范视图的重复计算与瞬时峰值分配。
   - 带 `layers`/`bbox`/`gap_tol` 等条件的局部闭环查询同样纳入工作区预算预留，超限时诚实降级为 `AreaCertainty::Unavailable`。
   - `doctor`/`schema` 改为零开销 `planned_rayon_threads()` 不再隐式初始化 Rayon 线程池；低 `RLIMIT_AS`（`<= 256 MiB`）自动收缩 Rayon 栈并在超限时受控返回 `RESOURCE_LIMIT`（修复 GitHub Actions Release 构建 160 MiB `RLIMIT_AS` 实测失败）。
6. **插件三维能力彻底拆解（`cad-enablers/src/enablers_impl.rs`）**：抽离共享 `build_enabler_output`，将 `recognition`（识别）、`semantics`（语义属性，如 Map 3D ObjectData）、`geometry`（原生/代理可测几何，`measurable`）拆分为三套独立字段；Map 3D 仅有 ObjectData 而无可用绘制图元时明确报告 `semantics.status="extracted"`、`geometry.status="none"`、`measurable=false`、`geometry_status="metadata_only"`，不再将属性解码与几何可用性混淆。
7. **GitHub Actions CI 兼容修复（`memory_budget.rs` / `mcp_stdio/output.rs`）**：将 `AtomicUsize::fetch_update`（在最新 Rust stable 下被弃用并在 `warnings = "deny"` 下报错）替换为 MSRV 兼容的 `compare_exchange_weak` 循环。
8. **测试范围诚实标注与新增反例回归**：明确 `tests/test_runtime_stress.py` 的 100 轮压测为顺序混合请求 + 间歇取消/并发写 + 周期性 RSS 采样（非全时硬实时峰值监控），并新增 `tests/test_review_hardening_regressions.py` 及 7 项 Rust 单测，逐一锁死上述全部 5 个审查反例、3 处并发/内存隐患、取消写回保护与三维插件能力模型。

## 2026-12-12 底层对照专项根因修复（几何拓扑、分层归属、精度与口径统一）

针对分层探针与 GEOS 独立真值对照暴露的 9 项底层缺陷及真实建筑图 `architectural_example-imperial.dwg` 墙层面积归属异常，完成全链路根因修复（不再依赖局部补丁）：

1. **P0 · 分层开放线段独立缝合 + `MIXED` 哨兵与真实图层彻底解耦（`scene_ir.rs`）**：
   - 开放线段图层驻留表将 `MIXED_LAYER_ID = 0` 严格限定为内部跨层哨兵，真实图纸中名为 `"MIXED"` 的图层分配独立非零 ID，彻底杜绝跨层面积泄露至真实 `"MIXED"` 图层。
   - 多图层开放线段空间同时执行“全图统一缝合（全图净面积/闭环列表）”与“按真实图层独立缝合（分层面积 `by_layer_net_area` 与 CSV）”，且禁止将跨层 `is_mixed` 闭环写入单层面积表；同时保护单层快速路径仅在无跨层闭环时启用。
   - 实测验证：`architectural_example-imperial.dwg` 在 `Wall`、`Wall,Windows`、`Wall,Doors`、`Wall,Doors,Windows` 及整图 5 种组合下，`Wall` 层闭环面积及 CSV 导出恒定收敛为 GEOS 真值 `21,240.0`（修复前引入门窗后误把 4 个孔洞之和 `266,760` 归给墙层）。
2. **P0 · 框选包含判断改用分轴比例容差（`scene_ir.rs`）**：
   - 新增 `bbox_axis_eps` / `bbox_contained_in_axes`（每轴 `max(dim * 1e-6, 1e-9)`），替换原先按长边计算的 `max(w, h) * 0.002`，修复细长框选区域（如 `[0,0,1000,10]`）将外围图框 `[-1,-1,1001,11]` 误纳入局部面积的问题。
3. **P1 · 闭环去重联合世界坐标包围盒（`scene_ir.rs`）**：
   - 将闭环行去重由 `HashSet<(u128, usize)>` 升级为 `HashMap<(u128, usize), Vec<[f64; 4]>>`，仅当规范签名与世界包围盒四边界均在 `rl_dedup_eps` 内重合时判重，彻底修复同心缩放嵌套轮廓（圆形/矩形/圆弧/直线/多段线）在自适应量化步长下签名碰撞导致 4 环折叠为 1 环的问题。
4. **P1 · 开放曲线分段保留解析弧参数与真实近似传播（`scene_ir.rs`）**：
   - `OpenSeg`、`EdgeCurveMeta`、`FaceEdgeStep` 与 `StitchedCycleLocal` 全链路保留 `ProjectedArc` 与 `is_approx`/`used_approx` 状态；当开放圆弧在交点切分时标记 `is_approx = true` 并传播至 `area_certainty = approximate`；未切分的开放圆弧闭环保留精确 `curve_segments` 透传至布尔并集层按统一 `AREA_REL_ERROR` 细化，使独立 `ARC` 拼成的相切圆与原生 `CIRCLE` 精度对齐（`628.318279`，相对误差 `< 1e-5`）。
5. **P1 · 含圆弧多段线精确框选裁剪长度（`scene_ir.rs`）**：
   - `build_poly_curve_segments_ocs_world` 扩展支持开放含 `bulge` 多段线，`length_in_rect` 优先沿 `curve_segments` 执行精确圆弧区间求交与 GL-8 弧长积分（`clip_LW` 恢复精确半圆长 `10π = 31.4159265359`）。
6. **P1 · 显式单位置信度与缺外参不可用原因统一口径（`dimensions_scale.rs` / `measure_search.rs` / `scene_ir.rs`）**：
   - 抽离共享 `area_m2_confidence_label` 与 `derive_area_m2_unavailable_reason`，统一 `measure`、`measure --loops` 与视口面积的置信度与不可用原因推导：显式 `--unit` 覆盖后 `measure --loops` 同步输出 `area_m2_confidence = "verified"`，缺外参场景如实报告 `"missing_xrefs"` 而非误报 `"loop_noding_budget_exceeded"`。

