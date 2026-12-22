# CAD 核心改造与验收记录

起点为 `main` 的 `1772e16`，版本 11.1.0，按实际合入和验收顺序追加。每节列出改动、验证与剩余边界。公开测试只含许可明确的夹具或自造最小图，内部语料只记录汇总。

## A00 · 构建身份与回归分母（2026-12-12）

- `build.rs` 自动发现同级 Rust 子包的清单、构建脚本和源码。实际构建输出已包含 `cad-kernel/src/curves.rs`。原调试构建为 `1772e167cff1-eef9ff9137f28e87`，本阶段为 `1772e167cff1-27bca372b1bf86ff`。锁文件 SHA-256 为 `125a261ec6c3e5a1936def959534922b36f73959c5654583e8a0471df4e0c98a`。
- [定向回归](../../scripts/eval/refactor_gate.py) 按参数指定候选程序，基线仅 G00 通过。G01–G09 覆盖窄节点、几何变更、投影、闭合和局部量算，P01 检查 PDF 语法和标题，D01 检查目录范围，X01 在同一 MCP 进程改外参。初次复跑原版和本阶段都为 1/13。异常不能作为预期的数值失败。修复一项就从 `KNOWN_FAILURES` 删除该项。发布验收使用默认严格模式。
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

## 2026-12-12 架构治理（几何内核统一与中间层瘦身 · A1–A5）

### A1 · 建立架构回归基线与修复视口曲线精度误报

- **首个偏差与根因**：`compute_clipped_model_region`（`scene_ir.rs`）仅按实体名、`projected_arc` 和 `seg_curvatures` 判断曲线近似，遗漏 `SceneEntity::curve_segments`（闭合 `bulge` `LWPOLYLINE`）与拼接环近似标记，导致 5 组圆弧多段线视口（`full`/`half`/`twice`/`halves`/`overlap`）经 64 边形离散化后产生 `-0.160561%` / `-0.132617%` 误差却仍声称 `area_certainty = "exact"`。
- **修复与回归锁死**：
  - `compute_clipped_model_region` 补齐 `curve_segments`、拼接环 `used_approx`/`curve_segments` 及多边形面积偏离解析面积时的强制 `used_curve_approx = true` 传播。
  - 新增自包含 MIT 架构治理套件 `tests/test_architecture_governance.py`，覆盖 19 组视口精度诚实性矩阵（`CIRCLE`/`LWPOLYLINE`/`ARC`/`RECT` × `full`/`half`/`twice`/`halves`/`overlap`）。
- **实测分母与剩余缺口**：Rust 单测 `240/240`、架构与审查回归 `34/34` 全绿；19/19 视口精度诚实性检查全部通过。剩余缺口将在 A2（统一曲线/轮廓/视口几何内核与完整视口解析复用、明确相交 `ARC` 口径）、A3（局部图层精度隔离、混层来源结构化与原因枚举化）、A4（按需分层拼环与请求内复用）、A5（架构门禁与全量验收）逐阶段收敛。

### A2 · 统一曲线、轮廓、拼环与视口计算内核

- **共享几何准备内核（`scene_ir.rs`）**：
  - 抽离 `collect_scene_input_degradations`、`collect_scene_area_inputs`（含显式 `AreaCollectScope`）、`poly_curve_bbox`、`area_contour_exact_bbox`、`materialize_contour_node_for_overlay` 与带世界/局部包围盒复核的 `deduplicate_area_contours_local`，让 ModelSpace 与 PaperSpace 视口彻底共享同一套可见性过滤、曲线保留、开放边 `src_arc` 保留与去重流程。
  - 引入 `PreparedModelRegionContours` 与 `evaluate_clipped_model_region`：规范化合并 `clip_polys_model`（`OverlayRule::Subject, FillRule::NonZero`），对未切到边界的连通分量（单轴对齐矩形走解析 bbox O(1) 证书，凹裁剪窗/旋转视口/多视口并集/带孔裁剪窗走 `i_overlay` `Difference` 高精度差集校验，绝不盲信外包框）直接复用 ModelSpace 解析与布尔内核 `strictly_nested_net_and_gross_local`；对被视口边界实际裁剪的分量统一按 `AREA_REL_ERROR = 8e-7` 细化曲线并由离散化步骤直接返回 `used_curve_approx`（将半圆裁剪误差从 `-0.160561%` 收敛至 `< 1e-4`，且诚实标记 `approximate`）。
  - PaperSpace `compute_paperspace_measure_breakdown` 按冻结层集合在请求内缓存 `PreparedModelRegionContours`，同冻结层多视口与 `model_visible_union` 共享单次拼环结果（单视口直接复用视口结果）；异构冻结层合并按需导出高精度世界轮廓并诚实传播曲线近似状态。
- **明确的相交独立 `ARC` 语义契约（`reconstruct_full_co_conic_open_arcs`）**：
  - 仅当同一 `(space, layer)` 下的开放 `ARC` 共享同一支撑圆锥（圆心与二次型 `U U^T + V V^T` 匹配）且角度区间无缝覆盖完整 `[0, 2π)` 时，无歧义还原为独立闭合解析圆锥轮廓（`ProjectedArc`），使 `CIRCLE`、`LWPOLYLINE` 与 4 条独立半圆 `ARC` 组成的两相交圆面积完全等价（均输出 `505.481393324`，`approximate`），且不填平任何内孔。
  - 非完整圆的部分开放弧链（如 120° 相交透镜孔、D 形半圆+直线）与开放直线网不触发恢复，继续保持平面分区与内孔扣除语义。
- **实测结果**：Rust 单测 `240/240`、架构与审查回归 `52/52`（含 L 形凹裁剪窗、圆环嵌岛、透镜孔与相交圆弧等价性）全绿；完整视口/双重复视口/互补双半圆视口并集均与 ModelSpace 逐位一致且保持 `exact`。

### A3 · 统一结果归属、局部图层精度与结构化诊断

- **局部图层精度隔离（`scene_ir.rs` / `measure_search.rs`）**：
  - `LoopOverlaySummary` 新增 `by_layer_certainty: HashMap<String, AreaCertainty>`，每个图层独立追踪本层闭合轮廓、本层独立拼环与本层布尔计算产生的曲线近似状态，不再把单层近似状态倒灌污染至全局或其他纯直线图层。
  - `measure_search.rs` 逐行消费 `by_layer_certainty`，仅在文档级完整性降级或净面积不可用（`out_net_area.is_none()`）时将全局降级状态 `combine` 下沉并清空全部图层面积。
- **闭环来源结构化（`scene_ir.rs`）**：
  - `ClosedLoopRow` 新增 `layer_kind`（`"single"` / `"mixed"`）与可选 `source_layers: Vec<String>`（跨层拼环时去重排序输出真实来源图层）；DCEL 稀疏维护跨层共边原始图层表 `coincident_edge_layers`（普通边零额外分配），彻底消除真实 `"MIXED"` 图层与跨层拼环的外部协议歧义。
- **结构化诊断原因枚举（`dimensions_scale.rs` / `scene_ir.rs`）**：
  - 引入 `DegradedScope` 与 `DegradedReasonKind` 强类型枚举及统一分类/优先级映射，集中驱动 `append_doc_degraded_reasons`、`append_scene_doc_degraded_reasons`、`has_doc_completeness_degradation`、`derive_area_m2_unavailable_reason` 与 `collect_scene_input_degradations`，取代散落的裸字符串判断。
- **实测结果**：Rust 单测 `240/240`、架构与审查回归 `54/54` 全绿；外部架构验收套件 **29/29（`failed: 0`）全部通过**。

### A4 · 按需拼环、视口复用与预算恢复

- 将拼环调度提取到 `scene_ir/stitch.rs`。用 `LoopWork` 区分整图、预留预算的整图和分层请求。闭环、审计和视口跳过分层计算。整图与各图层分别计算分组距离，只有原始边索引完全相同的分量才共享结果。分组持有索引，避免复制混层边。
- 统一闭环缓存和即时查询的工作集估算，纳入开放边、曲线和分层临时数据。缓存计入图层来源。同一请求按冻结集合复用视口准备结果，不同集合在最后一次使用后释放。等待闭环初始化可取消，取消及预算拒绝不再污染缓存。工作集估算不等同于进程 RSS 上限。
- 通过 `CADPEEK_TRACE_JSONL` 记录 `area.loops_summary` 和 `area.viewport_summary`。80 个独立矩形未重复拼环，跨层线穿过其中一个矩形后只重算 4 条边。1、4、16 线程分层结果一致，闭环和审计各执行一次整图面积汇总。两个互补视口仅准备一次。
- 调试构建 Rust 241 项通过，原架构及审查回归 54 项与新增 2 项通过。外部 91 张合成图 379 次调用正常退出，18 条旧回归和 29 条架构检查通过。

### A5 · 架构门禁与实图回归（2026-12-13）

- P2 检查模型和视口使用共享的几何准备及拼环入口，限制上层适配器直接调用布尔库。临时副本中故意绕过调度的反向测试确认门禁生效。缓存容量测试在独立进程中使用真实文件加载，防止并行预算测试清理全局缓存时干扰最近使用项的断言。
- 新增 `scripts/eval/area_sweep.py`。用 `CAD_BIN` 指定程序，`--dataset` 指定清单，`--directory` 递归取 DWG 和 DXF，`--out` 指定新的本地 JSONL。每张图独立进程测 Model，包含不打印层。每行仅保留分组号、内容指纹、大小、耗时、采样 RSS、精度和状态。退出码 0 表示全部获得数值，2 表示存在受控不可用，1 表示超时、错误或异常输出。
- 首轮调试构建源码指纹 `a3a9ba84c38f8dae`，每进程 1 个 Rayon 线程，6 个进程并发，工作集预算 1536 MiB，地址空间 3 GiB，单图 100 秒。1937 条路径，SHA-256 去重后 1879 份。跨行业 1050 条中 1003 有数值、41 部分可用、3 资源拒绝、2 超时、1 布局错误。国内 887 条中 873 有数值、11 部分可用、2 资源拒绝、1 空文件。无进程崩溃。抽样 63 张的 190 组可比图层均匹配，包括公开 66、跨行业 52、国内 72。
- 7 张超时或受限图以 3 GiB 工作集、6 GiB 地址空间、360 秒复测，6 张获得数值，1 张仍超时。单进程采样 RSS 最高 2193 MiB。显式模型布局先精确匹配，再兼容大小写，原先布局名为 MODEL 的 DXF 已复测通过。合并复测后 1883 条路径至少一次获得数值，52 条部分可用，1 个空文件，1 条超时。该统计衡量可用性，不证明绝对面积正确或默认预算下全部可用。
- 52 条部分可用逐项复测。24 条涉及读图跳过或恢复记录，12 条缺外参，15 条触发曲线布尔点数预算，1 条触发拼环预算。已将 `conic_overlay_point_budget` 与 `loop_noding_budget_exceeded` 区分，保持部分结果的净面积为空。
- 最终调试构建源码指纹 `319eb35e8f40b87a`。Rust 243 项连续三轮通过，Python 定向 61 项通过。集成 13 项、外部回归 18 项与架构检查 29 项通过。P2 和版本检查通过。前一轮 Python 套件 345 项通过、12 项 ODA 测试使用临时 Qt 离屏环境重跑通过、跳过 1 项、排除 3 项。最后的布局和原因码改动进行了定向复测，未重新运行完整语料或 Release LTO。

### A6 · 区分辅助对象与几何丢失（2026-12-13）

- 独立调用锁定的 acadrust 读取 24 个异常文件。23 个 DWG 的 59 条事件是已按原始数据保留的辅助记录，仅涉及视图、视图模型来源与关联边参数。仅对模型量算，在未跳过记录、无数据库修复且全部事件均在已验证范围时，保留原始恢复计数并单列保留数。图纸空间与写回完整性保护保持原有策略。
- 23 张 DWG 复测获得面积，另 1 张 DXF 报流提前结束，继续保守降级。面积可用性不等于关联对象可编辑或已经重建。

### A7 · 请求内复用读图结果（2026-12-13）

- CLI 和 MCP 的同步量算在同一请求内共用主文件文档，场景构建复用已验证的文件版本。仅绑定当前线程和主路径，嵌套作用域退出时恢复外层。重复访问检查输入是否变动，退出时释放请求引用，跨请求仍使用原有 LRU 策略。
- 关闭文档 LRU 后，普通量算和闭环量算各读一次；MCP 连续调用两次共读两次。三项自动化检查通过。保留原生量算补充字段与上下文。

### A8 · 大规模曲线布尔与切分诊断（2026-12-13）

- 继续使用 i_overlay。常规组维持原采样参数，超限组按扫角和仿射行列式分配弦段，以不重叠轮廓面积和作为联合面积的保守下界。每次布尔输入上限为 1,048,576 个点，最多 16 批。按横坐标处理完整闭环，已离开后续输入范围的整组外环和孔洞一并结算，其余按方向参与下一批。
- 最后一张曲线受限图在单线程调试构建、1536 MiB 工作集和 3 GiB 地址空间内用时 119.89 秒，返回 approximate，各层均有面积。保留单环超限和批数超限的降级路径。单层布尔失败仅清空对应层，整图失败仍清空全部派生面积。
- 分开报告候选对、原始切分事件和按参数去重后的有效切分数。切分失败不再同时误报闭环遍历超限。新增分批孔洞和重复接触点回归。

### A9 · 资源边界和验收（2026-12-13）

- 切分参数改为每条边独立收集，用同一条计算路径处理串行和 Rayon 并发。代价是从两侧访问候选对。临时参数、切分边和增量图结构分阶段预留内存，保留 600 万候选对和 150 万有效切分上限。超限返回 partial 和空净面积，追踪事件 topo.split_counts 报告停止时的原始事件、有效切分数与候选对数。
- 71,380 条边的单个密集分量在独立放宽上限实验中，处理 5,756,444 个候选对时已有 5,048,642 个原始事件和 4,500,018 个有效切分。简单去重仍超预算。已撤销试验性扩大上限的配置，保留安全降级。进一步处理需要跨分区合并共边、外环和孔洞并验证面积守恒。
- scripts/eval/area_sweep.py 新增 --working-set-mb 与 --retry-from。重试时沿用原输入分组和顺序，按分组和内容哈希核对超时及资源拒绝样本，重复内容有歧义时拒绝。--out 必须指定新文件。重试结果独立报告，不覆盖首次扫描。
- 最终源码指纹 1f9811fdd5139088。Rust 247 项、Python 定向 69 项（含低内存、线程组合、100 轮压力、CSV 和构建一致性）、集成 13 项、外部 91 图 379 次调用与 18 项回归、29 项架构检查通过。P2 和版本同步通过。中间构建复核 52 个历史异常输入的 588 行图层输出，CSV 的空值和三位小数均与 JSON 一致。

### A10 · 最终语料验收（2026-12-13）

- 同一源码 1f9811fdd5139088，dev 构建仅主包 opt-level=2，单进程 1 个 Rayon 线程，5 进程并发，工作集 1536 MiB，地址空间 3072 MiB，单图 150 秒。跨行业 1032/1050、国内 884/887 得到数值，共 1916/1937，零超时、零进程崩溃。首次报告另有 3 个资源拒绝、17 个部分可用、1 个空文件。
- 17 个部分可用中 3 个以退出码 0 携带 ResourceLimitExceeded。已用原始输出复核，评测脚本现将这类净面积为空的结果计入资源受限。合计 6 个资源受限，另有 14 个部分可用。首次报告保留原分类。
- 对中间构建的 8 个资源受限或超时样本用最终优化构建独立重试，2 进程、工作集 3072 MiB、地址空间 6144 MiB、单图 600 秒，8 个均有数值，其中 6 个补足最终首次扫描，另 2 个已在首次扫描成功。重试采样峰值 1925 MiB。原超时密集图在重试中耗时 135.01 秒。
- 按分组和哈希核对两次结果。合并后跨行业 1036/1050，国内 886/887，共 1922/1937。剩余 12 个缺失外参、1 个截断 DXF、1 个零字节输入、1 个密集线框切分超限。未替换输入，未将不完整结果计为面积可用。该统计仅验证模型空间面积可用性，未与每张图的独立面积真值对拍。

### A11 · 独立几何参照和拓扑内存（2026-12-13）

- 复现旧 T5 门禁误判。15 张公开图中，原脚本在面积 11/13、长度 8/13 达标的情况下仍退出 0。现按图报告误差、缺失参照和不支持的投影。完整模式下，误差超过阈值或缺少完整参照会退出 1。quick 模式仍只覆盖解析几何用例和跨命令一致性。
- 独立参照在评测端使用 ezdxf 展开可见块、过滤非打印层，再用 Shapely 计算投影线长和线网总面积。仅对所有路径均为有效简单闭环的整图计算独立净面积，按包含深度对各层并集加减。开口线网不参与该净面积对照。曲线展平存在误差，不能当作解析真值。
- 公开样本 lineweights.dwg 原长度 199.5 包含了非打印 Vport 图层的 37。现默认长度 162.5，与独立参照一致。模型和图纸空间共享图层判定，显式选层或包含非打印层可恢复。仅更新该样本长度快照和对应证据。
- 本轮严格 T5 退出 1。15 张公开图跨命令一致，5 个解析用例通过。8 张非零样本总面积和长度均达标，2 张双方均零，另外 5 张缺少完整独立参照（3 张网格、1 张实体或曲面、1 张外参）。独立净面积仅 1 张符合整图条件并达标。外参图此前观察到约 14.4% 总面积差异，仍需在完整展开外参后复核。未将这些数据外推至 1937 条路径。
- 端点聚类、切分边、边索引和半边构建分阶段释放临时表。单张约 136 万切分边的密集图，主包 dev opt-level=2，单 Rayon 线程，工作集 3072 MiB，地址空间 6144 MiB，显式包含非打印层。改前和释放临时表后各测一次，采样峰值 1137 → 671 MiB，耗时 104.09 → 101.04 秒，排序后完整 JSON 哈希一致。另一张超过 450 万有效切分点的线框图仍受保护上限约束。
- Rust 247 项、Python 定向 77 项、公开回归 20 项、独立参照测试 3 项通过，P2 和版本检查通过。未重跑全量私有语料。

### A12 · 验收脚本审查（2026-12-13）

- 旧 CI 在 L1a 读取不存在的 res，实际生产者把七个命令直接写在样本顶层。以 /bin/false 代替 CAD 仍得到 20 个样本通过。现在直接校验样本集合、七项命令、结构化错误码、成功响应、耗时和 RSS。同一反例被拒绝，140 次失败全部命中。Linux 评测使用 prlimit 和 GNU time 记录短命令峰值，真实 CLI 的 140 次调用均有峰值数据。
- 几何探针同时验证 21 个面积、5 个裁剪和 1 个点显示用例。分页按快照续读并验证偏移、数量、顺序及多重集。探针脚本在错误、空集合、分页缺失或确定性偏差时退出非零。快速入口使用合成图验证变换，完整入口才运行依赖转换缓存的诊断。跨格式、变换和工程量诊断中的差值仍需人工按指标解读。
- pytest 在收集时统一 CAD_BIN、MAIYULAO_CAD_BIN 和 CADPEEK_CLI_BIN，显式配置冲突时拒绝运行。无指定路径时本地采用较新的 debug 或 release 构建。公开快照和问答不再把不可用面积折成零。夜间任务核对公开图清单，并直接修改临时工作区中 acadrust 的 Git 依赖。已解析三份工作流，在临时副本检查 main 分支切换，未在 GitHub 执行上游构建。
- 真实 CLI 本地 CI 和快速总入口通过，分页 15/15、四类输出跨线程一致 60/60。全套 pytest 首轮 368 项通过、1 项可选中文图跳过。新增门禁反例与独立参照测试另跑 16 项通过。Node 运行时测试通过。完整独立 T5 的覆盖缺口沿用 A11，快速通过不能代替完整验收。
- 快照 --check 退出 1。canteen.dwg 表格数 2 → 5、总长度 16158261.776 → 16167905.656。sample_AC1014、AC1015、AC1018 表格数均 2 → 3，带外参的办公室图表格数 1 → 2。工程问答 58/60，QA17 和 QA45 的长度预期与当前输出不同，涉及 canteen 和 AC1018。保留旧快照及问答预期，尚需独立数据核对。

- 黄金回归改走 measure --loops，净面积增长和减少都按同一误差阈值检查。独立对照驱动要求子进程正常退出、输出与本次输入对应，使用临时目录隔离旧结果，空清单或部分失败返回非零。夜间上游联测和完整私有数据转换未在本轮运行。

### A13 · 四层验收入口（2026-12-13）

在仓库根目录使用同一份 CLI 和 PyO3 构建运行。开发依赖包含 Shapely 2、ezdxf 和 pytest。Linux 运行压力检查需要 GNU time 和 util-linux。Rust 工具链已配置时可省略第一行。

```bash
export RUSTUP_TOOLCHAIN=1.98.0
export CAD_BIN="$PWD/rust/cadpeek_rs/target/debug/maiyulao-cad"
.venv/bin/python scripts/eval/verify_layers.py
.venv/bin/python scripts/eval/verify_layers.py --layer contract
.venv/bin/python scripts/eval/verify_layers.py --layer independent --full
```

| 层 | 选择参数 | 基础检查及证据 |
|---|---|---|
| 运行可靠性 | runtime | 14 项。异常输入、进程退出和内存上限、线程矩阵、取消、断管、进程派生及资源回收 |
| 接口契约 | contract | 6 项。CLI、MCP 和 PyO3 构建及字段，分页、快照失效、缺外参降级和严格写回 |
| 内部一致性 | consistency | 34 项。15 张公开图总面积与净面积守恒、实体计数和图层长度汇总、文本顺序、外参坐标以及分层拼环 |
| 独立正确性 | independent | 6 项。直接用锁定的 acadrust 读取公开 DWG 的 35 条模型线段，核对长度 162.5。用 ezdxf 和 Shapely 对照 DXF 实体句柄、总面积、净面积、长度。另验解析几何和 6 份公开图签标注 |

- 每层设独立子进程和超时，默认每层 600 秒。支持重复指定 --layer。报告写入 .oracle_eval/verification 下的新目录，包含 summary.json、每层 JSON、JUnit XML 和日志。退出码 0 表示已选范围通过，1 表示失败，2 表示缺少证据或参数错误。单层失败不阻止其他已选层。空报告和重复测试标识会报错，跳过项按缺证据处理。
- 基础四层本机实测 60/60。CI 在构建完成后运行基础四层并归档 JSON，保留既有回归。旧脚本的 L1、L2、L3 是历史任务名，不能等同于四层验收。运行器反例 8 项通过。
- --full 另要求 15 张公开 DWG 的转换件，按内容哈希读取 .oracle_eval/dxf。逐图、逐指标对照总面积、净面积与长度。第四层实测 28 项通过、24 项缺证据，退出 2。缺证据包括 3 张网格、1 张曲面或实体、1 张外参各 3 项，以及 9 张缺独立净面积参照。公开图总面积和长度各有 10 张可比，含双方为零的 2 张。净面积只有 1 张可比。
- acadrust 直读能隔离应用中间层的偏差，仍与应用共享读取库。真实图签标注只证明相应字段。以上结果不涵盖完整私有语料，也未消除 A12 的快照差异或两道长度问答。

### A14 · 长度规则与已复现的偏差（2026-12-13）

- scene_ir/length.rs 集中描述长度贡献。普通线、三维投影、多线和其他几何分别归类。沿用模型空间规则，标注、填充、遮挡和非打印层默认不贡献长度，显式选层可以覆盖打印属性。先按区域裁剪，再汇总、缩放和舍入。长度是图面几何统计，三维投影包含多个子段，不能直接解释为材料用量。
- 分类单测通过，覆盖显式选层、遮挡、非有限值及越界值。合成 Layout1 含一条长 5 的线、SOLID 和标注。旧构建的图纸总长为 50，分层合计为 5。加入视口和 Defpoints 后，新增回归仍在旧构建得到 50，预期 5。

### A15 · 模型和纸面共享长度口径（2026-12-13）

- 模型与图纸空间共用 LengthPolicy。视口投影和裁剪边界不计入原生纸面长度。纸面总长与分层长度使用同一批贡献，保留原可见实体数的统计范围。显式 include_occluded 传递至原生纸面量算和闭环。
- 旧版反例修正为 5。缩放 2 倍得到 10，含非打印层得到 12，单选 Defpoints 得到 7，裁剪至半段得到 2.5。每项均核对纸面、总长和分层合计。既有九种视口场景通过。
- 15 张公开 DWG 的 `measure --layout Model --no-rotate --json` 改前和改后逐字节一致。新构建 Rust 测试 250 项通过。

### A16 · 原始 DWG 到长度贡献的核对（2026-12-13）

- 运行 `scripts/eval/verify_layers.py --layer independent` 在本次报告的 `length_trace/` 下生成每张公开图的 JSON 汇总及 JSONL 明细。只追踪 lineweights、sample_AC1018 和 canteen 三张图，固定 Model、关闭自动旋转。生产 CLI 不生成追踪文件。
- 单行用原始 Handle、INSERT 路径、子项和本次场景序号区分。序号只在本次输出内有效。明细包含原始类型、源图层、部分类型的局部长度、场景类型、包围盒、场景长度、贡献和过滤原因。块变换后的长度不能直接与块定义中的局部长度相比。
- 直属可见 LINE 逐条核对端点、XY 长度、图层、出现次数及未遮挡时的打印规则。三图分别核对 35、26、22835 条。正长度贡献均找到源 Handle，累计与 CLI 一致。这个检查共享读取库，未独立证明三维投影、遮挡判断和块展开正确。
- AC1018 具有正贡献的 3DSOLID 对应 2 个源 Handle、36 条正长度记录、合计 130.230876。canteen 对应 141 个源 Handle、5889 条正长度记录、合计 1778155.823987。历史问答预期保持不变。
- 三份 JSONL 共 51281 行，重新求和与 CLI 在精度范围内一致。首轮运行可靠性 12/14，MCP 退出超过期限，万行文本 audit 耗时 11.02 秒。同期在编译并执行新旧版本对比，尚不能据此判定原因。维持原阈值单跑运行可靠性 14/14。首轮接口契约 6/6、内部一致性 35/35、独立基础检查 6/6。未重跑完整独立参照和私有语料。

### A17 · 三维直棱投影与重合诊断（2026-12-13）

- 旧路径先按面展开再连接起点。相邻面会重复使用棱，反向引用还可能形成错误的对角线。用 ezdxf 构造 3 × 4 × 5 长方体，R2010 SAT 和 R2013 SAB 均复现旧版 24 行、长度 52。新路径在单体直棱且相邻面引用成对时，按 acadrust 的棱记录各取一次。无法解析、含曲线或引用检查失败时整件沿用原路径。受损引用有回退测试。
- 长度沿用三维棱投影累计的口径。长方体现在有 12 条棱，4 条垂直棱投影为零，上下边分别贡献 14，合计 28。二维线网并集为 14。两个完全重合的镜像、缩放、旋转块实例分别计量。两实例投影累计 144。上述用例已接入第四层。
- 原始 DWG 对照逐个汇总 ACIS coedge 对棱的引用，使用源放置参数和 INSERT 变换核对 Scene IR 端点、长度和出现次数。AC1018 核对 2 个实例 27 条棱，canteen 核对 51 个实例 816 条棱。仍共享 acadrust 解析器。食堂图其余 153 个有正长度贡献的三维实例没有通过这项独立逐棱核对的覆盖条件。
- 在第四层的 length_trace 目录查看 *.projection.json。Shapely 分别计算单实例和整张图的三维投影线网并集，支持反向边及局部重合。AC1018 三维累计 130.230876 → 65.115438，并集保持 32.557719。canteen 三维累计 1778155.823987 → 1667485.709209，并集 832120.045028 → 795169.405272。重合可来自不同高度或不同实例，不能把重合长度全部扣减，也不能从线网推断材料用量。

### A18 · 按差异来源更新长度回归（2026-12-13）

- `update_public_snapshot.py --solid-baseline <旧版CLI> --drawing <公开图相对路径>` 可重复指定图纸，默认预览。显式 --write 仅更新选中图纸的长度和对应证据。新旧三维实例集合必须相同，整图长度变化必须与三维查询的合计变化吻合。缺失实例或无关差异会拒绝更新。历史快照、修复前实测和修复后实测分别留存。
- 三个 AC1014、AC1015、AC1018 样本总长均从 6847.861 变为 6782.745。canteen 从 16167905.656 变为 16057235.541，变化来自 51 个实例的 37 个源 Handle。原快照为 16158261.776，早先的偏差仍需另查。保留所有表格数、面积和问答答案。
- Rust 251 项、第四层基础检查 10 项、验收脚本反例 14 项和公开图回归（含 AC1018 SAB 专项）均通过。构建一致性、P2、版本检查通过。未重跑完整第四层和 1937 张私有语料。

### A19 · 曲线棱的投影与逐棱核对（2026-12-13）

- 以半径 3、高 5 的直立圆柱做解析验证。旧版俯视投影累计 93.6433545677。按空间棱各计一次，上下两个圆应为 12π，竖向棱投影为零。现测 37.699111843，按过圆心的半平面裁剪后为 6π。这一口径保留不同高度的重合棱。
- 三维实体优先读取 acadrust 的棱和配对 coedge。圆弧、整圆和椭圆复用场景椭圆投影、长度、包围盒与裁剪。交线使用上游 B 样条数据，处理方向与齐次权重，投影长度沿用折线近似。单体检查、引用配对或支持的参数范围检查失败时，整件回退到原展开路径。回退结果尚无同等精度保证。
- canteen 的 204 个实例包括 51 个纯直棱、108 个直线与圆锥曲线混合、15 个纯圆锥曲线、26 个三类混合和 4 个直线与交线混合。共逐项核对 4396 条直棱、1276 条圆锥曲线棱和 340 条样条棱，合计 6012 条。样条中 96 条带权。另核对直属 LINE 22835 条及 AC1018 的 2 个三维实例、27 条棱。
- 对照从原始 coedge 引用、实体放置和 INSERT 变换出发。每条曲线取 1024 段，直棱长度绝对容差 1e-8，曲线长度容差 1e-6 + 1e-4 × 参照长度。A2568 存在投影后易混淆的直棱与圆弧，需区分解析曲线并核对弧中点。A2560 的第 88 条记录是投影成两点的交线，不能靠点数判为直棱。先匹配直棱，再用 rstar 核对样条投影顶点到参照折线的距离，每条记录只消费一次。共用 acadrust 读取 DWG，因此仍可能漏掉读取层的共同错误。
- Rust 239 项库测试、10 项 CLI 测试、3 项原始数据和解析用例全部通过。

### A20 · 长度差异归因与第四层覆盖范围（2026-12-13）

- 对比 A18 与 A19 两个 CLI 的 Model 空间、关闭自动旋转的量算结果。15 张公开图的净面积和总面积均未变，14 张输出逐字节相同。canteen 总长 16057235.5408 → 15426429.3766。三维实例集合相同，153 个实例改变，三维贡献 1667485.709209 → 1036679.545008，合计变化 −630806.164201。仅更新这张图的长度快照及归因记录，上一轮证据移入 `solid_projection_history`。A18 之前的历史快照差异仍未归因。
- 整图和单实例报告均用 `length` 表示贡献，`chord_length` 表示采样折线长度。canteen 有 141 个贡献源 Handle、4622 行正长度记录，折线长 1036663.633896，XY 线网并集长 531886.805154。重合统计只比较折线与其并集，避免把约 15.911112 的曲线采样差计入重合。投影累计变化不能解释为实际材料节省。
- 首次公开回归在快照写完前读取到旧长度，落盘后重跑 15 张公开图及 AC1018 SAB 专项共 21 项通过。验收脚本、构建一致性与诊断定向测试 24 项通过，P2、版本同步和差异格式检查通过。第四层基础检查 10/10。完整第四层 32 项通过、0 项失败、24 项缺参照，退出码 2。基础检查包含在完整套件内，不能相加。
- 完整第四层中，真实 DWG 对应的独立 DXF 量算参照覆盖 21/45 个字段。总面积和长度各 10/15，净面积仅 1/15。9 张图没有满足参照条件的简单闭合集，缺净面积。canteen 的实体与曲面投影、三张 AC1014/1015/1018 样本的网格投影、办公图的外部参照各影响整张图的三个字段。应优先补独立净面积参照，并为复杂投影与外参建立分项判据。未重跑 1937 张私有语料和远程 CI。

### A21 · 源数据丢失与验收误判排查（2026-12-13，问题仍在）

运行 `CAD_BIN="$PWD/rust/cadpeek_rs/target/debug/maiyulao-cad" .venv/bin/python -m pytest -qs --tb=short scripts/eval/source_loss_checks.py`。该文件需显式运行，未加入默认门禁。当前 8 项中 1 项基准通过、7 项反例失败。已有 T5 参照、四层调度、验收契约、构建一致性测试共 26 项通过。本阶段保留生产实现和原验收判据以便复现。

1. **坐标在入场景时丢失。** `cad-kernel/src/transform.rs` 的 `Mat4::from_insert_cell` 已包含完整三维变换。`scene_ir.rs` 的 `visit_insert` 在父子变换合成之前调用 `cell.mat2d()`，直线分支只传入端点 XY。用局部 XZ 平面 4 × 5 矩形，先用 ezdxf 炸开再量算与解析结果一致。保留 INSERT 时，法向 (0, 0.8, 0.6) 应得周长 16、面积 16，法向 (0, 1, 0) 应得 18、20。实测均为 8、0，measure、loops、audit 的净面积都为 0，measure 给出 exact 且未降级。普通二维闭合多段线套两层变换，完整矩阵相乘为单位阵，仍得到 8、0。修复时让完整矩阵贯穿块与外参，在叶实体完成本地坐标转换后再投影。以展开前后几何等价验收，单修 LINE 会漏掉嵌套块。
2. **展开状态没有贯穿。** 损坏 SAT 与一条长 5 的线并存。inspect 发现一个不可展开实体，query 返回零个三维实体，measure 仅返回 5，query、measure、audit 都未降级。inspect_engine 单独统计空展开，explode_bridge 的非缓存接口只保留展开结果，measure_search 从场景和文档收集诊断。应区分合法空投影、按规则排除、回退、失败与超限，向受影响的量算字段传递原因。不要因长度展开失败一律清空无关面积。
3. **现有逐棱检查缺少正向清单。** raw_reference 的三维分组从场景出发，固定的实例和棱数量能防一部分回归，无法对任意输入证明源实例逐个有去向。直属 LINE 检查也不涵盖块内 LINE。应从原始块引用独立建立期望实例表，按源 Handle、完整引用路径、阵列行列与子项核销，保留重复次数、过滤理由和失败记录。
4. **严格参照可能给错数。** t5_oracle.visible_paths 遇到未覆盖类型可直接跳过。双线 MLINE 应为 20，实际参照 0。完全被 WIPEOUT 覆盖的线应贡献 0，参照给出 8.485281。两个合成用例应用均正确。独立实现缺失时应给受影响字段标明缺参照，避免静默跳过。
5. **零覆盖能通过旧验收。** 四条 LINE 构成 4 × 3 矩形，应用净面积 12。closed_net 要求每条路径独立闭合，旧版 t5_quantities_eval 完整命令得到 net_compared=0、退出码 0 并打印 PASS。新版 verify_layers --full 会标缺参照。应按字段报告期望数、可比较数、通过数与缺失原因，对缺项统一返回 incomplete。CI 当前默认只调用四层基础套件。

真实样本边界：跨行业清单的 516 张 DXF，ezdxf 成功读取 512 张，3 张 DXFStructureError、1 张 DXFTypeError。只筛模型空间直属实体，含 MLINE 12 张、WIPEOUT 14 张，类别可重叠。含指定三维、网格、多线或遮挡类型的 21 张执行 inspect 与 measure，未复现展开告警冲突。对其中满足多线或遮挡条件的图进行严格长度对照，12 张缺参照，其余未观测到超 1% 的整图差异。未发现直属倾斜 INSERT 含直属高差 LINE 的组合。另抽查按大小升序的前 130 张缓存 DXF，有 1 张含直属倾斜 INSERT，未命中该组合。上述反例证实可触发条件，无法据此推算全库错误率。

### A22 · 保留三维块变换（2026-12-13）

- 场景递归传递内核 Mat4，父子矩阵合成后才投影。外参插入基点包括 Z。直线、点、三维多段线、样条和圆锥曲线使用完整坐标，三维线框在相机投影时应用矩阵线性部分。
- 原始 4 项坐标反例在重建 CLI 后全部通过。两种倾斜矩形的周长与面积分别为 (16, 16) 和 (18, 20)，measure、loops 和 audit 的面积与预先展开的世界坐标一致。双层变换的平面矩形恢复为 (18, 20)。

### A23 · 参照覆盖与退出码（2026-12-13）

- 旧 T5 完整模式分别检查净面积、总面积和长度的覆盖数。有效差异和执行错误优先返回 1，参照不完整返回 2。四条直线围成 4 × 3 矩形的负控从退出 0 改为 2。旧版单独的 quick 模式继续只检查解析用例和内部守恒。
- 严格参照遇到未支持的 MLINE、MESH、WIPEOUT 时报告具体缺口。双线和遮挡用例检查应用的解析预期，并要求参照要么给出正确量、要么明确拒绝。尚未为这些类型提供独立完整几何解算。已把 A21 诊断接入四层入口。T5、验收脚本和四层调度定向测试共 25 项通过。

### A24 · 展开状态与平面实体统一处理（2026-12-13）

- 跨块、外参保留 ACIS 和 MLINE 展开完整性计数，缓存只复用完整线框。查询与量算共同报告投影不完整。线框不参与二维闭环构面，投影告警单独传播，避免无关的净面积消失。受损实体、长 5 的线和 4 × 3 的矩形合图验证，query、measure、audit 均降级，保留已知长度 19 和面积 12。
- 两类二维多段线使用同一个平面变换，法向及标高先进入三维矩阵再投影。裁剪多边形按阵列单元变换，子项共享已变换的边界。T5 参照明确对出双零时也计入覆盖。A21 的八项诊断及三个 T5 参照用例通过。全库扫描另记降级和展开不完整标记。

### A25 · 从源三维实体核对实例（2026-12-13）

- raw_reference 从三个公开 DWG 的模型空间前向遍历可见块，不依赖场景分组得到预期实例。以源 Handle、完整引用路径、阵列行列逐个核销，再对每条棱检查投影。放置变换按实例预计算，阵列使用 acadrust 的 array_points。固定图计数继续作为额外约束。范围限于这些图的可见三维实体，尚未覆盖所有实体类型、动态块过滤和跨文件引用。
- 新增正向核对后原始数据 3 项通过。canteen 204 个实例和 6012 条棱、AC1018 2 个实例和 27 条棱未发现遗漏。公开图及 SAB 21 项、写回 3 项通过，未修改快照。

### A26 · 端点相接的独立净面积参照（2026-12-13）

- 通过 Shapely line_merge 合并开放路径，要求结果非空、简单、逐环闭合，不使用容差补缝。完整 4 × 3 直线矩形现在能独立核对净面积 12，T5 退出 0。附加悬空线后净面积缺参照，退出 2。断边和重复分支均拒绝认证。A23 的原始缺口现在由带悬空线的用例持续验证。
- 新增正反例后，源数据诊断和 T5 参照共 12 项通过。此规则没有定义带分叉、开口、跨层遮挡的工程净面积。

### A27 · 四层验收及全库回归（2026-12-13）

- 同一调试构建的运行可靠性 14/14、接口契约 7/7、内部一致性 35/35。完整第四层 40 项通过、0 项失败、24 项缺参照，退出 2。9 项缺简单闭合集、3 项受遮挡影响、9 项受网格影响、3 项涉及外参。公开图独立净面积对照仍只有 1/15。通过的合成用例不能补入真实图分母。
- 采用 Model 并包含非打印层。首轮共 1937 条路径，1879 份不同内容，6 个进程、每进程 1 个 Rayon 线程、1536 MiB 工作集、3 GiB 地址空间、单图 100 秒。1915 条有数值、14 条部分可用、5 条资源拒绝、2 条超时、1 条空文件。
- 仅复测首轮超时与资源拒绝的 7 条，按组与 SHA-256 核对重复次数。2 个进程、3 GiB 工作集、6 GiB 地址空间、单图 360 秒。6 条取得数值，单进程记录到的峰值 RSS 为 1822 MiB。两轮合计 1921/1937 条至少一次有净面积数值（99.17%），按不同内容为 1863/1879。仍有 14 条部分可用、1 条超时、1 条空文件。该统计只描述可用性。未完成所有实体的来源追踪、复杂投影与外参真值验证或超大拓扑专项优化。

### A28 · 交点切弧后的布尔面积（2026-12-13）

- mechanical_example-imperial 的 66 个环逐环检查不足以验证净面积。一个 52 边环有 46 条仍有解析参照的弧，另有 3 条弧在切分后失去参照，旧逻辑把整环退回粗弦。现在仅保留被切分边的拓扑弦，其余弧在叠加时重新采样，结果仍标近似。
- 同一公开图净面积由 579.474856589 变成 580.120801198，GEOS 细分参照约 580.14222，相对差约 0.0037%。总面积由 603.704312953 变成 604.340180019。只更新该图量算回归期望，保留既有容差及历史诊断。该结果仍有切弦误差，不能当作精确圆弧求交。

### A29 · 超大构面热点与分配（2026-12-13）

- 用历史超时记录的内容哈希复核同一份 6,688,923 字节 DWG。Model、包含非打印层、1 个 Rayon 线程。66,461 条线段切为 1,363,958 段，形成 334,452 个环。分层还要独立处理 66,381 条线段。改前限时 120 秒重新追踪，程序已在嵌套判定，峰值 RSS 698,132 KiB。历史 360 秒超时没有完整 RSS。
- 改前按 20 ms CPU 时间间隔抽样，舍弃前 400 个过渡样本，剩余 998 个中 344 个栈涉及 within，378 个涉及 overlay。它们是局部窗口样本。对边界相触候选，若凸内环内有一块超过既有外溢容差、且与外环完全分离的正方形，可提前拒绝包含。其余模糊候选复用 i_overlay 差集求外溢，省去重复求交。凹槽、跨槽、贴边正反例均测试了有无边索引两条路径。
- 端点网格改为边查边插。首个分量的网格容量从 3,670,016 降至 917,504，移除 43,646,656 字节的格号表。取消 228,680,608 字节双向步记录，保留边元数据，以 8,795,408 字节索引按方向取值。上述容量处在不同阶段，不可相加推断 RSS。
- 调试构建第一遍实测，工作集 3072 MiB、地址空间 6144 MiB，190.18 秒完成，峰值 RSS 678,680 KiB。全图及分层分别判定 319,420、319,511 个轮廓的深度。净面积 288.051479302、总面积 318.559505332，approximate，loops_incomplete=false。仍超出 100 秒初筛预算，结果没有独立工程标注。

### A30 · 独立净面积与写回守恒（2026-12-13）

- 默认 T5 和第四层共用 GEOS 参照。显式环保留自身边界，开放线网用 polygonize_full 分离面、切边和悬空边。独立用 STRtree 求嵌套层次。两档弦高和两档网格的四次净面积需收敛，超出容差或路径不完整均缺证。该参照来自独立转换的 DXF，未引入生产时 Python 回退。
- 旧 T5 实测 15 张跨命令守恒，净面积 6/15、总面积和长度各 10/15 可对照，未见超差，退出 2。净面积余下 9 张包括无可见线网 2、无效路径 1、网格敏感 1、遮挡 1、网格或三维面 3、外参 1。历史 A26 的简单闭环算法仍可单测，正式门禁已改用独立构面。
- 写回原子发布前，双向核对实体句柄、类型、归属、公共属性、块基点和成员顺序。按类型核对常用几何、阵列、属性及 ACIS 载荷。上游原样往返发现 AC1014、AC1015、AC1018 写 DWG 及 AC1014 写 DXF 时，多行属性与属性定义丢失内嵌 MTEXT，纯文本保留。默认 DWG 拒绝有损发布，显式允许有损时返回降级。DXF 走既有告警及严格拒写策略。罕见类型未全量比对专用字段，ACIS 同库转换不能独立证实形状。

### A31 · 从源文件到场景的正向核对（2026-12-13）

- 公开 15 图模型空间共枚举 47,744 个可见源实例、2,152 个块单元。47,048 个单行实例逐一核对类型、句柄、引用路径及图层，直线、点、圆弧、椭圆及多段线等增加坐标检查。210 个三维实例核对 6,093 条棱。34 个多行展开实例只核对来源及有输出，452 个 ATTDEF 只计数。未证明所有附属属性值、表格单元或展开行完整。
- 办公图有 795 个块单元和 3 个外参实体。另以两个源文件复用相同句柄，覆盖非零基点、倾斜法向、镜像、非均匀缩放及 2×3 阵列。14 个引用单元中的 36 个实例逐一核销，等量替换一条直线触发重复实例错误。外参身份仍由测试夹具及引用路径推导，生产场景没有独立文件身份字段。
- 写回 15 图 × 2 种格式，默认 24 项未发现差异、3 项 DXF 降级、3 项 DWG 拒写。测试校验原文件哈希，对 AC1018 额外检查显式允许有损 DWG 写回后必须报告属性退化。

### A32 · 资源复测与构建一致性（2026-12-13）

- 最终调试构建单线程、1536 MiB 工作集、3072 MiB 地址空间复测，180.16 秒完成，RSS 678,624 KiB。与 A29 两次完整 JSON 的 SHA-256 一致，均形成 334,524 行。两个时间均为单次观测，未据此更新全库可用率。
- Rust 244 项库测试、10 项 CLI、5 项源数据测试通过。首组定向测试 103 项通过，1 项机械图快照仍读取重建前的 PyO3 数值 579.474856589。重建并核对 CLI、PyO3 和源码构建标识后，以新进程复测该快照和写回共 5 项通过，机械图返回 580.120801198。P2 架构门禁和版本同步检查通过。

### A33 · 四层复验（2026-12-13）

- 运行可靠性 14/14、接口契约 7/7、内部一致性 35/35。独立正确性 45 项通过、0 项失败、19 项缺证。净面积缺 9 张，总面积和长度各缺 5 张，完整验收和旧 T5 都退出 2。该轮针对公开图及指定超时图，未重扫 1,937 条路径。

### A34 · 来源字段与开曲线（2026-12-13）

- 查询实体及块实例增加 source_document_id。主图为 0，已解析外参按规范路径排序去重，在当前快照内从 1 编号。同文件重复挂载共用来源号，结合 insert_handle_path 区分位置。块实例的编号代表持有 INSERT 的文档，referenced_document_id 代表已解析的外参目标。不要跨快照复用这些编号。新增字段不返回文件路径。派生数字按来源、空间、插入路径隔离。
- 同句柄主图及两个外参、重复挂载和同坐标点的 CLI、MCP、PyO3 查询对拍通过。Rust 另核对嵌套外参、分页、派生数字和是否包含顶点。
- 开口含弧多段线把参数区间传给构面边。内部切分按弓形与三角形积分分配面积，以变换后的弧长差分配长度，保留实际图顶点并在叠加时连接至对应曲线端点。相交位置仍来自弦段，保留近似标记。机械图的 66 个环中，此前 24 个丢失源弧的切分边恢复参数区间。

### A35 · 构面方向与包含判定（2026-12-13）

- 同一版弧参数下，关闭凸面快速判断时单线程耗时 255.36 秒，启用后为 162.22 秒。两次净面积相差 0.000011302，未达到逐字节等价。这两次是定位实验，不能据此宣称数值正确或作为最终提速结果。
- 检查发现原先使用加上曲线积分的符号选择平面图内外面，窄面有翻转风险。改为平移到局部原点后按弦图定向，分解后再积分。曲线积分遇到反向或低于面积阈值时使用弦面面积，保留近似标记和 topo.arc_orientation_conflict 诊断。大图全图及分层合计记录 2,250 次冲突，计数含重复计算。
- 包含判断共用点与边界判定，索引查询取较短水平射线，凸面支持线排除共边邻面，重心需严格位于内部。新增镜像、倾斜、凹槽、边界及窄面反向测试。

### A36 · 独立净面积的证据分级（2026-12-13）

- 仅在验收端用 ezdxf 从源目录绑定外参，按重绘顺序检查遮挡，保留 3D 投影长度缺证记录。显式闭环和开放线网分开处理。GEOS 分别执行有效性修复、相交切分、polygonize_full 构面和包含关系核对。严格共线的往返闭环单列计数，网格舍入使窄环变成线时保留原坐标，非零开放线坍缩时拒绝认证。
- 每图使用两档弦高及两档网格，净面积跨度超过相对 0.0025% 且绝对差大于 1e-11 时保留分网格估计，拒绝作为通过依据。独立净面积与应用比较仍执行 0.01% 门限。新增开缝、极薄闭环、共线往返、零长线、外参和投影长度隔离测试。
- 食堂图诊断发现 44 条零长线，28 条共线闭环。仅开放线网使用更细网格的诊断实验中，弦高 1e-4 时，网格 1e-8 与 1e-9 分别得到 34,419 和 31,152 个面。两组都不能替代工程标注。

- 机械图查询源弧后净面积为 580.142518567，独立参照为 580.142217543，绝对差从约 0.02142 降到 0.000301。新增独立覆盖包括两个净面积零值样本和三个版本的同一示例。地理定位图模型空间为 0 实体，填充图有 322 个实体但没有 T5 可见路径，二者都不能证明非零面积正确。

| 公开图 | 网格 1e-6 的净面积 | 网格 1e-7 的净面积 | 限制 |
| --- | ---: | ---: | --- |
| 块表 | 148.600671 | 148.354293 | 构面数 316 与 314 |
| 办公外参 | 47411424.086510 | 47432674.086221 | 构面数 798 与 805 |
| 图签 | 4359.611396 | 4382.632114 | 构面数 50 与 49，悬线数 0 与 1 |
| 食堂 | 缺证 | 缺证 | 非零开放路径在网格上坍缩 |

以上取弦高 1e-5。不能根据应用返回值选择网格。固定网格估计仅用于定位，四张图仍缺少独立确认的闭合关系。

### A37 · 固定构建复验（2026-12-13）

- CLI 与 PyO3 使用源码标识 8021c0c9add62282。Rust 库 249 项、CLI 10 项、源数据 6 项通过。四层验收运行可靠性 14/14，契约 8/8，一致性 35/35，独立正确性 55 项通过、0 项失败、9 项缺证。旧 T5 净面积 11/15，毛面积 14/15，长度 11/15，两套验收都退出 2。改变 CADPEEK_EVAL_OUT 会同时改变 DXF 缓存根目录，以上采用已有参照的默认目录复测。
- 超大图使用同一调试构建，单线程、1536 MiB 工作集、3072 MiB 地址空间。与验收同时执行耗时 247.21 秒、RSS 692384 KiB，单独复测 148.92 秒、RSS 697444 KiB。两次 JSON 逐字节一致。共 340008 行，净面积 288.030832958，毛面积 318.569076092，未截断、未降级，仍为近似。与 A32 环数及面积有变化，不能据此确认数值正确。未重新扫描 1937 条路径，未提交或推送。
