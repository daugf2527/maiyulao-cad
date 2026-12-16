# 运行时重构验证记录

## A04 外部程序的截止时间与回收

2026-12-12 在 Linux 调试构建中，`cargo +1.98.0 test --manifest-path rust/cadpeek_rs/Cargo.toml -p cad-sidecar --offline --locked -- --nocapture` 通过 3 项单元测试及 22 项集成测试。独立进程连续 100 次模拟输入阻塞超时，文件描述符、线程、直接子进程计数从 `(4, 2, 0)` 回到 `(4, 2, 0)`。另测父进程先退、后代持有 stdout 或 stderr、输出超限、非零退出、取消和正常响应。测试仅使用本地模拟进程，无 CAD 插件。

OCR 和 Accore 共用一次单调时钟预算，覆盖启动、三路管道、等待和结果解码。Unix 用非阻塞管道与 poll 分批读写，至多每 25 ms 检查一次取消。管道关闭前保留进程组长，Linux 先用 waitid 的 NOWAIT 观察退出，再清理同组后代和回收组长。预算耗尽时先终止进程树，内核尚未确认退出则交给后台线程回收。OCR 每条输出管道限 4 MiB，Accore 每条输出管道和 JSON 文件各限 16 MiB。未配置 OCR 的诊断沿用 `sidecar_not_configured`。

Windows 的 Job Object 和同步 I/O 取消分支尚未实机验证。系统进程创建、文件读取及 JSON 解码在调用边界检查预算，不能强制抢占单次系统调用或解码。已脱离进程组的后代不在 Unix 组信号的保证范围内。

### A04 文件边界回归

补测 Accore：16 MiB 加 1 字节的稀疏文件返回 `FileTooLarge`，截断的 JSON 返回 `JsonParse`，后代持有 stderr 时返回 `Timeout`。同一命令复测 4 项单测、22 项集成测试全部通过。

合并其他模块后重新执行上述命令，4 项单测和 22 项集成测试仍通过。100 次超时前后的文件描述符、线程和直接子进程计数均为 `(4, 2, 0)`。该计数覆盖本次阻塞输入路径，不能证明任意插件都无泄漏。

## A03 调度与回包

2026-12-12 用 `cargo +1.98.0 test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --offline --locked mcp_stdio` 复测原有 15 项 MCP 用例，全部通过。请求在读端解析一次，任务登记和非阻塞入队在同一个临界区完成。登记保留到写端发帧，取消用独立令牌标识请求代次。默认最多排队 64 个任务，排队和运行中的输入合计最多 64 MiB（按原始帧体计量）。满队列返回 JSON-RPC `-32001`，附 `data.retryable = true`。控制回包与工具回包各自限量，写端逐帧取出并在发送前复查取消。

### A03 真实管道回归

执行 `MAIYULAO_CAD_BIN=rust/cadpeek_rs/target/debug/maiyulao-cad .venv/bin/pytest -q -s tests/test_mcp_transport.py`。Linux 构建 `1772e167cff1-fb4f0aa7a7a28495` 的 4 项回归通过。用一个工作线程冷读公开的 canteen.dwg，再提交 65 个查询，满队列拒绝和 ping 两帧合计 3.69 ms 到达。取消排队及执行中任务后，同 ID 新请求正常返回。旧探针把所有非成功响应视作断言失败，新用例单独校验过载错误码和重试标志。

保持 stdin 开启、关闭 stdout 后进程在 5 秒限时内以错误退出。输出管道设为 4 KiB 且始终不读时，2.07 秒报 `frame write timed out` 并退出。另用旧断管探针测空队列和 65 个待处理请求，两组均在 7 秒内以退出码 1 结束。取消大图后 ping 0.4 ms、轻查询 366.4 ms，旧版轻查询约 3.156 秒。以上是单次调试构建观测，解码器内部仍不能强制抢占。Windows stdio 尚未验证，通用阻塞读写器也不提供这一截止时间保证。

若工具已经运行，结果队列容量耗尽时返回 `-32002`，并附 `executed = true` 和 `retryable = false`。此时文件写入可能已生效，客户端需要先核实目标文件。若控制通道也满则关闭连接。正常 EOF 最多等待接收完的任务排空 10 秒，关停时再留 150 ms 给工作线程退出。超期的第三方代码可能继续运行到 CLI 进程退出，嵌入式调用方需留意此限制。

## R11 线程上下文

MCP 定向测试现为 22 项，全部通过。将工作派发到 Rayon 前调用 `RequestContext::capture()`，在每个任务内部执行 `context.run(|| …)`。它保存外参权限、规则快照和请求取消令牌。无规则请求会临时清除工作线程上层的规则，避免 Rayon 窃取任务时继承其他请求设置。单线程池的嵌套任务测试验证了异常展开后原有三项状态都能恢复。

### R11 Python

26 个 PyO3 计算入口复用一个独立的 Rayon 池，计算和等待前用 `allow_threads` 释放 GIL。默认 2 至 4 线程，栈 8 MiB。在首次调用前设置 `CADPEEK_PYTHON_THREADS` 指定正整数，配置或建池错误会直接返回。线程池和初始化结果在当前进程内复用。清理缓存直接在调用线程释放 GIL 后执行。已使用扩展的进程若再 fork，子进程使用继承状态时会报错，请使用 Python 的 spawn 启动方式。图纸目录批次的工作池仍独立设置。

构建 `1772e167cff1-dd9b1fb01be03874` 的 `tests/test_python_runtime.py` 5 项通过。分别设置 1、2、4 个池线程，宿主 `RAYON_NUM_THREADS=8`，每组由 6 个 Python 线程交错发起 24 个查询和 6 次清缓存。各次实体序列相同，跟踪日志中每个进程只有一次建池记录，实际线程数符合设置。另测无效配置和 fork 后清缓存报错。此次离线构建的 maturin 元数据查询缺少 r-efi 5.3.0，使用 `cargo +1.98.0 build --locked --offline --lib` 产生的调试动态库，在独立临时 Python 包内加载并检查 build_id，未覆盖已安装的扩展。

### R11 CLI 与 MCP 线程矩阵

CLI 初始化全局 Rayon 池失败会返回错误，`doctor --json` 的 `rayon_threads` 和跟踪事件 `runtime.rayon` 显示实际计算线程数。Linux 构建 `1772e167cff1-6daed083761fa034` 用 `RAYON_NUM_THREADS` 和 `CADPEEK_MCP_WORKERS` 分别取 1、2、4，交叉测试 9 个组合。每组向新进程提交 8 个 sample_AC1018.dwg 轻查询，核对返回 ID 多重集、错误状态和进程线程名。72 个请求全部成功，实际线程数与配置一致，单组耗时 0.097 至 0.145 秒，进程高水位 71.2 至 78.34 MiB。该数据只覆盖公开小样本和轻查询。

### R11 Node

保留已有同步方法。新增 `await inspectAsync(file, extraArgs, opts)`、`await runJsonAsync(args, opts)` 和 `await runAsync(args, opts)`。加载模块前可设置正整数 `CADPEEK_NODE_CONCURRENCY`，默认同一模块实例内最多 2 个异步子进程，超过返回 `CADPEEK_BUSY`。同步接口不参与异步限流。子进程经 spawn 直接传参，使用 `opts.signal` 取消。stdout、stderr 并行排空，默认各限 64 MiB，可用 `maxBuffer` 指定字节数。需要大输出时将独占的 Writable 传给 `runAsync` 的 `stdout`，管道负责背压和结束输出流，此时 stdout 不缓存在内存中。失败时流目标可能仅包含部分内容，发布文件前务必检查 Promise 成功。两种 JSON 方法在 CLI 成功退出且收齐输出后才解析。

Node 22.22.2 用 `node --test --experimental-test-isolation=none tests/node_runtime.test.js` 通过 4 项，覆盖双管道各 400,000 字节、背压、截断 JSON、非零退出、写入失败、限流、取消和启动失败。此处隔离参数用于本机受限运行环境，测试自身仍启动独立子进程。另用上述 Rust 构建验证 `inspectAsync` 对 sample_AC1018.dwg 返回的 bbox 与同步 CLI 一致。

## R10 MCP 在途容量

每个服务实例在启动时读取 `CADPEEK_MCP_INPUT_MB` 和 `CADPEEK_MCP_OUTPUT_MB`，默认各 64 MiB。输入按原始字节与已解析对象估重两者的较大值收费，其中数组按容量、字符串和对象键按容量、对象按键值对估重。单个输入超过上限返回 `-32003`，标明未执行且原样重试无效。同一工具因其他在途任务暂时占满输入预算，仍返回可重试的 `-32001`。单帧原有的 32 MiB 传输上限独立生效。JSON 解析本身的临时分配和映射容器额外开销未纳入这个估重。

输出用 serde_json 的 `to_writer`、`collect_str` 和 base64 的 `Base64Display` 分块转义和编码。一个工具回包只保留一份最终帧，扩容前按字节申请额度，用 `try_reserve_exact` 分配，直到发完或丢弃才释放。达到限制后返回 `-32002`，控制帧仍有独立通道。该额度只计序列化帧，不含工具内部原始 JSON 和图像。上游接口可查 [serde_json](https://docs.rs/serde_json/latest/serde_json/fn.to_writer.html) 和 [base64](https://docs.rs/base64/latest/base64/display/struct.Base64Display.html)。

Linux 构建 `1772e167cff1-3b6f53389f382b27` 通过 23 项 MCP Rust 用例、5 项真实管道用例。把输入和输出预算都调至 1 MiB，发出 50,000 个零的稠密数组，再请求 canteen.dwg 全实体，分别收到 `-32003` 和 `-32002`，随后的轻查询与 ping 均成功。取消后 ping 耗时 0.3 ms、轻查询 78.3 ms。四次连续大图摘要的进程高水位在单工作线程和四工作线程下分别为 192.53、367.84 MiB，耗时分别为 11.357、3.823 秒。工作线程增多仍显著增加计算阶段的内存需求。

### R10 与 R11 取消边界复测

取消在队回包时按令牌精确摘除，在锁外丢弃整帧并归还字节额度，无须等待写线程恢复。已经开始的帧继续由写端完整处理。换行输入直接复用行缓冲，先检查 ID 格式再复制。MCP 工作线程创建失败时取消初始化并回收已启动线程。构建 `1772e167cff1-29782366d5565057` 通过 24 项 MCP 单测、5 项真实管道测试。新增的单测用 1 KiB 额度证明取消后立即能再次构造回包。另在 2 线程私有 Python 池上从 6 个调用线程同时查询 canteen.dwg 并交错清缓存，两次清理和 6 个查询均在 50 秒内结束，结果实体相同。

Node 曾出现子进程已退出、目标 Writable 在 final 阶段仍然阻塞时，取消请求不会结束 Promise 的情况。新回归在修复前复现了悬挂，修复后直到输出结束都保留取消监听，退出时解除监听。Node 的 5 项用例全部通过，包括该阶段取消后重新占满两个并发名额。

### 两套本地语料各取最大文件的取消延迟

同一构建，单 MCP 工作线程分别冷读两份清单中最大的图纸，150 ms 后取消，紧接着提交 ping 和公开小图查询。以下每组仅测一次，时间从发送取消开始计。两组均未收到被取消任务的回包，线程数保持 7，文件描述符由读取中的 4 个回落至 3 个。

| 语料 | 大图字节 | ping | 小图回包 | 进程峰值 | 小图完成时 RSS |
|---|---:|---:|---:|---:|---:|
| 跨行业 | 45,689,373 | 0.5 ms | 2.841 s | 622.27 MiB | 87.13 MiB |
| 国内 | 41,163,072 | 0.5 ms | 2.811 s | 1,135.13 MiB | 131.04 MiB |

控制通道及时响应仍不能保证工作线程立即可用。解码阶段的协作取消只能在可返回的检查点生效，进程峰值可能继续上涨。此测试无法定位各次内部分配的调用点，也不能外推 1,937 张图纸的尾延迟。

## 阶段三 · 内存分配归因、共享计费、预算补齐与并发压测（2026-12-12）

### 1. 高峰图与小文件高膨胀图逐段 RSS 归因

在独立进程内按阶段实测匿名高峰样本（解析 `load_cad_doc` → 场景 `build_normalized_scene` → 闭环 `closed_loops_all` → 检查/JSON → 光栅 PNG → 矢量 PDF）：

| 样本（匿名） | 源文件 | 实体数 | 解析 HWM | 场景 HWM | 闭环 RSS | PDF 原峰值 | PDF 96×预算后峰值 |
|---|---:|---:|---:|---:|---:|---:|---:|
| H01（国内最大） | 39.26 MiB | 489,829 | 1,020.2 MiB | 1,239.5 MiB | 871.0 MiB | 2,340.7 MiB (39.9s) | **1,132.2 MiB (11.37s)** |
| H02（国内次大） | 23.10 MiB | 486,834 | 997.5 MiB | 1,250.1 MiB | 1,042.1 MiB | 2,667.0 MiB | 受预算保护降级 |
| H03（小文件高膨胀） | 7.99 MiB | 4,447 | 618.8 MiB | Drop 后 126.1 MiB | — | — | 估重修正不再错误滞留 |
| H06（原基线 591 MiB） | 1.89 MiB | — | 94.3 MiB | 111.8 MiB | — | 136.5 MiB | 136.5 MiB |
| X01（跨行业最大） | 43.57 MiB | 199,627 | 610.1 MiB | 610.1 MiB | 771.3 MiB | 1,961.4 MiB | **637.8 MiB (15.21s)** |

- **核心根因**：矢量 PDF 导出在 `pdf_export/layers.rs::adapt_page` 中调用 `lopdf::content::Content::decode(&data)` 将纯内容流展开约 80–100 倍为 `Operation` 堆结构，造成单页大图 +1.3 至 +1.7 GiB 峰值尖峰。以 `CADPEEK_PDF_OCG=0` 对照验证 `H01` 从 2,397.4 MiB 降至 1,120.0 MiB 后，将 `adapt_page` 分配前预算校准为 `data.len().saturating_mul(96)`，超限时诚实退回平面矢量 PDF 并标记 `degraded = true, degraded_reasons = ["pdf_layers_unavailable"]`；公开小图仍完整保留 OCG 结构化图层（`tests/test_pdf_layers.py` 4/4 通过）。
- **小文件高膨胀修正**：`H03`（7.99 MiB，仅 4,447 实体）在 `acadrust::CadDocument` 内膨胀至 ~493 MiB，旧估重仅按 10×文件大小算 80 MiB 导致 `CORE_DOC_CACHE` 长期钉住。现升级 `doc_loader::estimate_doc_bytes_for_doc` 深度累加实体、Hatch 路径、多段线顶点、样条控制点/节点、`graphic_data`/`raw_dwg_data` 及非图形对象，并与 DWG 20× / DXF 10× 取较大值。

### 2. 共享对象按最后引用计费与缺失预算补齐

- `memory_budget.rs` 新增全局统一账本 `TOTAL_RESERVED` 与 `SHARED_LIVE` 及自有租约 `Lease`（`reserve_shared()`），由缓存条目与被借用 `Arc` 共同持有，**直到最后一个 `Arc` 引用释放时才归还额度**；当请求预算受 `SHARED_LIVE > 0` 阻塞时触发单次无重入 `evict_idle_caches_once()` 驱逐空闲缓存后重试。单测 `shared_lease_charges_until_final_arc_reference_drops`（3/3）验证了借用期间不提前退还、尾引用释放后立即可再借用。
- `scene_ir.rs`：`NormalizedScene` 持有 `_mem_lease: Lease`，延迟视图包装为 `LeasedAllLoops` / `LeasedCanonical`，新增分配前申请额度的 `try_canonical_scene()` 与 `try_closed_loops_all()`。
- 缺失预算补齐：`topology.rs::diff_impl_opts_with_theme`（双图对比预算）、`health_annotate.rs`（`(*doc_arc).clone()` 前克隆与编码预算）、`pdf_export.rs` / `publication.rs` / `layers.rs`（PDF 场景、校验与 OCG DOM 预算）。

### 3. 解码取消三方案实测与架构决策

在最大跨行业图 `X01`（43.57 MiB）上实测三种取消形态（冷读 150 ms 后取消，随即测 `ping` 与小图查询延迟）：

| 方案 | `ping` 延迟 | 紧随小图查询 | 内存回收 | 决策结论 |
|---|---:|---:|---|---|
| MCP `WORKERS=1`（单工阻塞） | 0.6 ms | 3,857.6 ms | 等解码结束 | 仅单核退化场景 |
| MCP `WORKERS>=2`（默认多工） | 0.8 ms | **104.2 ms**（快 37×） | 保留热缓存 | **保留默认进程内多工**：避免 500 MiB+ `CadDocument` IPC 反复序列化与丢失热缓存 |
| 独立子进程 `SIGKILL` | — | **84.9 ms**（kill+reap 7.6 ms + CLI 77.4 ms） | 100% OS 立即回收 | 已有 CLI / Node 子进程路径提供硬抢占隔离，按需选用 |

### 4. 三档限额、1/2/4 线程矩阵与 100 轮混合压测

新增 [tests/test_runtime_stress.py](../tests/test_runtime_stress.py)（3/3 通过，总耗时 4.32 s）：
- **三档 `RLIMIT_AS`（160 / 256 / 512 MiB × 3 轮）**：`doctor` 9/9 成功，`canteen.dwg` `inspect` 9/9 受控返回 `RESOURCE_LIMIT`，零信号崩溃。
- **1/2/4 线程矩阵**：`RAYON_NUM_THREADS ∈ {1,2,4} × CADPEEK_MCP_WORKERS ∈ {1,2,4}` 共 9 组 × 8 请求 = 72/72 成功，ID 多重集一致，无死锁。
- **100 轮混合压力**：冷暖交替 + `clear_caches` + 取消 + 断管（4 KiB 满缓冲不读超时退出）+ 同目标并发写回，验证退出码、文件完整性、线程/FD/子进程无泄漏且取消后无残留发布。

## 文档身份 spike：预登记阈值与本地计次（2026-12-16）

本节的 R1–R4 是文档身份 spike 的预登记阈值编号，与上文 R10、R11 章节无关。

### 预登记（先登记后测量）

以下四条阈值在测量之前登记，逐字照录；测量结果只记录达成与否，不改写阈值文本。

- R1（无条件）：6 个读动词在 CLI 与 MCP 上 identity_computes == 1/文档/请求；身份派生不引入额外子图解析（消除 drawing_snapshot_version 冷路径重解析）。
- R2（go/no-go）：windows-latest release 二进制、R1 去重后、64 MiB 合成闭包上的热 MCP query --limit 1：身份开销 p50 ≥ 20 ms 或 ≥ 请求墙钟 15% → 实施 Windows stamp 快路径；否则延后并由 doctor 报 identity_fastpath=false 且在文档给出实测值；公开样本只报告不判定。
- R3（计次目标）：Linux + CADPEEK_VERIFY_CONTENT=1：热 MCP query 宿主全量哈希 ≤ 2/请求（1 次派生 + 1 次请求末复核）、每个子图 ≤ 1；CLI 冷请求宿主 ≤ 2、子图 ≤ 1。
- R4（正确性）：windows-latest 上把 xref_office 副本整体移到另一目录/盘符后 doc_id 不变；改写任一外参子文件后 doc_id 改变；改回内容后恢复原值。

### 方法

- 插桩：设置 `CADPEEK_TRACE_JSONL` 后，每个 CLI 命令与每个 MCP `tools/call` 写一条 `identity.summary`，字段依次为 `verb`、`transport`、`identity_computes`、`identity_cold_paths`、`host_hashes`、`child_hashes`、`hashed_bytes`、`stats`、`xref_replays`、`child_parses`、`identity_us`、`total_us`。`verb` 为不带 `cad_` 前缀的动词名，`transport` 为 `cli` 或 `mcp`，其余为非负整数。未设置时不建计数作用域、不读时钟，计数调用只做一次线程局部读取，CLI 也不做额外的参数解析。计数作用域经 `RequestContext` 随 Rayon 任务传递。
- 计数口径：`identity_computes` 为派生文档身份 token 的次数，含 `drawing_snapshot_version` 缓存提示命中后的复用；`identity_cold_paths` 为 `drawing_snapshot_version` 冷路径次数；`host_hashes` 与 `child_hashes` 为文件版本读取中实际执行全量哈希的次数，读取外参子文件时计入 `child_hashes`，其余计入 `host_hashes`；`stats` 为文件元数据读取次数；`xref_replays` 为外参依赖复核（重放路径解析）次数；`child_parses` 为外参子图解析次数；`identity_us` 为哈希、重放与派生耗时；`total_us` 为请求墙钟，MCP 取工具派发前后，CLI 取命令执行前后。
- 已知口径偏差：字体文件同样经文件版本读取做全量哈希，且不在子文件读取作用域内，因此 render 的 `host_hashes` 与 `hashed_bytes` 含字体文件。本机每次 render 哈希字体文件 2 次（单个字体文件约 19.5 MB），扣除后 CLI render 宿主哈希为 3 次、MCP render 为 2 次。
- 环境：Linux（WSL2）debug 构建，设置 `CADPEEK_VERIFY_CONTENT=1`，让 Linux 每次读取都做全量哈希，近似 Windows 的计次。计时只供参考，所有本地计时待 CI windows-latest 复测。
- 样本：公开样本 `xref_office` 三件复制到临时目录，宿主只引用 `Landscaping_REV1.dwg` 一个外参，`title-block.dwg` 未被引用；合成闭包为运行时生成的 R12 DXF，宿主经组码 1 引用同目录的 `child.dxf`，同样只有 1 个外参。
- 计次来源命令：`cd rust/cadpeek_rs && cargo +1.98.0 test --no-default-features --features cli --test cli_identity_trace -- --nocapture`。CLI 每条都是独立进程，即冷请求；MCP 每个样本一个会话，依次调用 inspect、query、measure、render、audit、diff，再调用一次 query 作为热请求。连跑两轮计数完全一致。

### 本地计次基线

两个样本都只有 1 个外参子图，各行计数在两个样本上相同；`hashed_bytes` 与耗时随样本大小变化，不列入下表。

| 动词 | 通道 | 样本 | identity_computes | identity_cold_paths | host_hashes | child_hashes | child_parses | xref_replays |
|---|---|---|---:|---:|---:|---:|---:|---:|
| query | CLI | xref_office 副本 | 3 | 1 | 7 | 5 | 2 | 3 |
| query | CLI | 合成闭包 | 3 | 1 | 7 | 5 | 2 | 3 |
| query | MCP | xref_office 副本 | 3 | 1 | 6 | 5 | 2 | 3 |
| query | MCP | 合成闭包 | 3 | 1 | 6 | 5 | 2 | 3 |
| inspect | CLI | xref_office 副本 | 0 | 0 | 2 | 0 | 2 | 0 |
| inspect | CLI | 合成闭包 | 0 | 0 | 2 | 0 | 2 | 0 |
| inspect | MCP | xref_office 副本 | 0 | 0 | 2 | 0 | 2 | 0 |
| inspect | MCP | 合成闭包 | 0 | 0 | 2 | 0 | 2 | 0 |
| render | CLI | xref_office 副本 | 0 | 0 | 5 | 0 | 1 | 0 |
| render | CLI | 合成闭包 | 0 | 0 | 5 | 0 | 1 | 0 |
| render | MCP | xref_office 副本 | 0 | 0 | 4 | 0 | 1 | 0 |
| render | MCP | 合成闭包 | 0 | 0 | 4 | 0 | 1 | 0 |
| audit | CLI | xref_office 副本 | 1 | 0 | 7 | 2 | 3 | 1 |
| audit | CLI | 合成闭包 | 1 | 0 | 7 | 2 | 3 | 1 |
| audit | MCP | xref_office 副本 | 0 | 0 | 7 | 1 | 2 | 1 |
| audit | MCP | 合成闭包 | 0 | 0 | 7 | 1 | 2 | 1 |
| measure | CLI | xref_office 副本 | 1 | 0 | 6 | 2 | 1 | 1 |
| measure | CLI | 合成闭包 | 1 | 0 | 6 | 2 | 1 | 1 |
| measure | MCP | xref_office 副本 | 1 | 0 | 5 | 2 | 1 | 1 |
| measure | MCP | 合成闭包 | 1 | 0 | 5 | 2 | 1 | 1 |
| diff | CLI | xref_office 副本 | 0 | 0 | 2 | 0 | 0 | 0 |
| diff | CLI | 合成闭包 | 0 | 0 | 2 | 0 | 0 | 0 |
| diff | MCP | xref_office 副本 | 0 | 0 | 1 | 0 | 0 | 0 |
| diff | MCP | 合成闭包 | 0 | 0 | 1 | 0 | 0 | 0 |
| query（热） | MCP | xref_office 副本 | 2 | 0 | 6 | 3 | 0 | 3 |
| query（热） | MCP | 合成闭包 | 2 | 0 | 6 | 3 | 0 | 3 |

计时参考（单次运行，debug 构建，待 CI windows-latest 复测）：xref_office 副本的热 MCP query `identity_us` 为 3,758 µs，`total_us` 为 4,961 µs；合成闭包为 82 µs 与 404 µs。宿主只有约 3.4 MB，且 R1 尚未去重，这组数字只作报告，不用于 R2 判定。

### 结论

- R1：基线不满足。query 冷请求派生身份 3 次、热请求 2 次，且每次冷请求走 1 次 `drawing_snapshot_version` 冷路径，在冷路径中再解析一次子图（`child_parses` 为 2，场景构建与冷路径各 1 次）；inspect、render、diff 不派生身份（0 次）；MCP 会话中 audit 命中场景缓存，派生 0 次。由后续接入工作消除。
- R2：本地没有 Windows 原生数据，默认延后 Windows stamp 快路径，由 doctor 报 identity_fastpath=false；原生数据由 `.github/workflows/identity-spike.yml`（仅 workflow_dispatch 手动触发）采集，待 CI windows-latest 复测。本地计时只作参考，不作判定。
- R3：基线不满足。热 MCP query 宿主全量哈希 6 次/请求、子图 3 次（目标宿主 ≤ 2、子图 ≤ 1）；CLI 冷请求中 query 宿主 7 次、子图 5 次，audit 宿主 7 次、子图 2 次，measure 宿主 6 次、子图 2 次（目标宿主 ≤ 2、子图 ≤ 1）。inspect、diff 的 CLI 冷请求宿主 2 次、子图 0 次，已在目标内。
- R4：待原生复测。当前身份 token 仍按绝对路径计算，本地 Linux 搬迁检查在 v2 接入后执行。
