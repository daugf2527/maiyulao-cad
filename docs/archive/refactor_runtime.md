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

26 个 PyO3 计算入口复用一个独立的 Rayon 池，计算和等待前用 `allow_threads` 释放 GIL。默认 2 至 4 线程，栈 8 MiB。在首次调用前设置 `CADPEEK_PYTHON_THREADS` 指定不超过 Rayon 线程数上限的正整数。配置或建池失败时直接返回错误，下次计算会重试，无需重启进程。建池成功后，当前进程复用同一个线程池，不再读取线程数配置。清理缓存直接在调用线程释放 GIL 后执行。已使用扩展的进程若再 fork，子进程使用继承状态时会报错，请使用 Python 的 spawn 启动方式。图纸目录批次的工作池仍独立设置。

构建 `1772e167cff1-dd9b1fb01be03874` 的 `tests/test_python_runtime.py` 5 项通过。分别设置 1、2、4 个池线程，宿主 `RAYON_NUM_THREADS=8`，每组由 6 个 Python 线程交错发起 24 个查询和 6 次清缓存。各次实体序列相同，跟踪日志中每个进程只有一次建池记录，实际线程数符合设置。另测无效配置和 fork 后清缓存报错。此次离线构建的 maturin 元数据查询缺少 r-efi 5.3.0，使用 `cargo +1.98.0 build --locked --offline --lib` 产生的调试动态库，在独立临时 Python 包内加载并检查 build_id，未覆盖已安装的扩展。

### R11 CLI 与 MCP 线程矩阵

CLI 初始化全局 Rayon 池失败会返回错误，`doctor --json` 的 `rayon_threads` 和跟踪事件 `runtime.rayon` 显示实际计算线程数。Linux 构建 `1772e167cff1-6daed083761fa034` 用 `RAYON_NUM_THREADS` 和 `CADPEEK_MCP_WORKERS` 分别取 1、2、4，交叉测试 9 个组合。每组向新进程提交 8 个 sample_AC1018.dwg 轻查询，核对返回 ID 多重集、错误状态和进程线程名。72 个请求全部成功，实际线程数与配置一致，单组耗时 0.097 至 0.145 秒，进程高水位 71.2 至 78.34 MiB。该数据只覆盖公开小样本和轻查询。

### R11 Node

保留已有同步方法。新增 `await inspectAsync(file, extraArgs, opts)`、`await runJsonAsync(args, opts)` 和 `await runAsync(args, opts)`。加载模块前可设置正整数 `CADPEEK_NODE_CONCURRENCY`，默认同一模块实例内最多 2 个异步子进程，超过返回 `CADPEEK_BUSY`。同步接口不参与异步限流。子进程经 spawn 直接传参，使用 `opts.signal` 取消。stdout、stderr 并行排空，默认各限 64 MiB，可用 `maxBuffer` 指定字节数。需要大输出时将独占的 Writable 传给 `runAsync` 的 `stdout`，管道负责背压和结束输出流，此时 stdout 不缓存在内存中。失败时流目标可能仅包含部分内容，发布文件前务必检查 Promise 成功。两种 JSON 方法在 CLI 成功退出且收齐输出后才解析。

异步调用可用 `opts.input` 将 UTF-8 字符串或 Buffer 写入标准输入，例如 `await runJsonAsync(["eval", "-", "--json"], { input: "return 6 * 7;" })`。省略 `input` 时子进程的标准输入仍然关闭。

Node 22.22.2 用 `node --test --experimental-test-isolation=none tests/node_runtime.test.js` 通过 4 项，覆盖双管道各 400,000 字节、背压、截断 JSON、非零退出、写入失败、限流、取消和启动失败。此处隔离参数用于本机受限运行环境，测试自身仍启动独立子进程。另用上述 Rust 构建验证 `inspectAsync` 对 sample_AC1018.dwg 返回的 bbox 与同步 CLI 一致。

## R10 MCP 在途容量

每个服务实例在启动时读取 `CADPEEK_MCP_INPUT_MB` 和 `CADPEEK_MCP_OUTPUT_MB`，默认各 64 MiB。输入按原始字节与已解析对象估重两者的较大值收费，其中数组按容量、字符串和对象键按容量、对象按键值对估重。单个输入超过上限返回 `-32003`，标明未执行且原样重试无效。同一工具因其他在途任务暂时占满输入预算，仍返回可重试的 `-32001`。单帧原有的 32 MiB 传输上限独立生效。JSON 解析本身的临时分配和映射容器额外开销未纳入这个估重。

输出用 serde_json 的 `to_writer`、`collect_str` 和 base64 的 `Base64Display` 分块转义和编码。一个工具回包只保留一份最终帧，扩容前按字节申请额度，用 `try_reserve_exact` 分配，直到发完或丢弃才释放。达到限制后返回 `-32002`，控制帧仍有独立通道。该额度只计序列化帧，不含工具内部原始 JSON 和图像。上游接口可查 [serde_json](https://docs.rs/serde_json/latest/serde_json/fn.to_writer.html) 和 [base64](https://docs.rs/base64/latest/base64/display/struct.Base64Display.html)。

更新（2026-12-18）：上段记录的是 v11.3 的行为。v11.4 起，只读结果超过单条结果上限（`CADPEEK_MCP_RESULT_MB`，默认 6 MiB，有效值不超过 `CADPEEK_MCP_OUTPUT_MB` 与 32 MiB）时返回 `isError` 的 `OUTPUT_TOO_LARGE` 工具结果，已经写了文件的调用返回精简回执；tools/call 只在在途容量争用、或连这两种回包都放不下时返回 `-32002`。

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

新增 [tests/test_runtime_stress.py](../../tests/test_runtime_stress.py)（3/3 通过，总耗时 4.32 s）：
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
- 更新（2026-12-18）：上一条是接入 v2 前的基线结论，已由下文“接入后本地复测”中的 R4 小节取代：本地 Linux 搬迁检查已执行，v2 身份在整体搬迁后不变；Windows 结论仍待 CI windows-latest 复测。

### 接入后本地复测（待 CI windows-latest 复测）

待 CI windows-latest 复测：本小节的计次、搬迁与计时结论均来自本地 Linux（WSL2）debug 构建；Windows 原生结果由 `.github/workflows/identity-spike.yml`（仅 workflow_dispatch 手动触发）复测，该作业在 Windows runner 上先以 debug 构建运行 `doc_identity` 单元测试与 `cli_doc_id_acceptance`、`cli_doc_id_compat` 黑盒测试，再构建 release 二进制计时。

首次在 windows-latest 运行若失败于与身份无关的 cfg(test) 代码，按平台补 cfg 门控修复，不删除步骤、不放宽断言

#### 定义（先于本地复测写定）

上文“方法”中的计数口径只用于基线；接入后的计次按下面的口径统计，R2 统计量在任何 windows-latest 数据之前定义。

计数口径（接入后）：`identity_computes` 只在文档身份派生函数 `XrefDependencies::doc_id` 内计数，每次派生计 1（含无外参时直接返回宿主 token、场景缓存命中后用缓存依赖重新派生）；legacy v1 token 与 doc_id 在同一次派生中求出，不另计数；请求内身份槽位的登记、查询与比较不计数。

R2 统计量（先于 windows-latest 数据定义）：“身份开销 p50 ≥ 请求墙钟 15%”按两个 p50 之比判定，即同一组计量请求（不含预热）的 `identity_us` p50 ÷ `total_us` p50 ≥ 0.15；“≥ 20 ms”为 `identity_us` p50 ≥ 20000 µs；任一成立即实施快路径。逐请求比值的 p50 不用于判定。

R3 CLI 子句判定范围：原文未限定动词，按字面适用于 6 个读动词的冷 CLI 请求；render 的宿主计数先扣除字体文件哈希再判定；只有 query 设回归护栏断言，其余动词只报告不断言。

R4 覆盖范围：外参闭包深度不超过 4 层（`DEFAULT_XREF_MAX_DEPTH`）；第 5 层及更深的子图不参与解析，深度截断时不标记依赖不完整，这些子图改写后 doc_id 不变（已知限制，本版本不改）。

#### 计次对照表（基线 vs 接入后）

计次来源命令同上文“方法”（`cli_identity_trace -- --nocapture`），设置 `CADPEEK_VERIFY_CONTENT=1`；两个样本都只有 1 个外参子图（N = 1），各行在两个样本上相同，每格为“基线 → 接入后”。CLI 每条都是冷请求；MCP 每个样本一个会话，依次调用 inspect、query、measure、render、audit、diff（audit 在同一会话的 measure 之后，命中同一场景键），最后再调用一次 query 作为热请求。连跑两轮计数完全一致。

| 动词 | 通道 | identity_computes | identity_cold_paths | host_hashes | child_hashes | child_parses | xref_replays |
|---|---|---:|---:|---:|---:|---:|---:|
| inspect | CLI | 0 → 1 | 0 → 0 | 2 → 2 | 0 → 1 | 2 → 2 | 0 → 0 |
| inspect | MCP | 0 → 1 | 0 → 0 | 2 → 2 | 0 → 1 | 2 → 2 | 0 → 0 |
| query | CLI | 3 → 1 | 1 → 0 | 7 → 2 | 5 → 2 | 2 → 1 | 3 → 1 |
| query | MCP | 3 → 1 | 1 → 0 | 6 → 1 | 5 → 2 | 2 → 1 | 3 → 1 |
| measure | CLI | 1 → 1 | 0 → 0 | 6 → 5 | 2 → 2 | 1 → 1 | 1 → 1 |
| measure | MCP | 1 → 1 | 0 → 0 | 5 → 4 | 2 → 2 | 1 → 1 | 1 → 1 |
| render | CLI | 0 → 1 | 0 → 0 | 5 → 5 | 0 → 1 | 1 → 1 | 0 → 0 |
| render | MCP | 0 → 1 | 0 → 0 | 4 → 4 | 0 → 1 | 1 → 1 | 0 → 0 |
| audit | CLI | 1 → 1 | 0 → 0 | 7 → 6 | 2 → 3 | 3 → 3 | 1 → 1 |
| audit | MCP | 0 → 1 | 0 → 0 | 7 → 7 | 1 → 2 | 2 → 2 | 1 → 1 |
| diff | CLI | 0 → 1 | 0 → 0 | 2 → 4 | 0 → 1 | 0 → 1 | 0 → 0 |
| diff | MCP | 0 → 1 | 0 → 0 | 1 → 3 | 0 → 1 | 0 → 1 | 0 → 0 |
| query（热） | MCP | 2 → 1 | 0 → 0 | 6 → 2 | 3 → 1 | 0 → 0 | 3 → 1 |

render 的 host_hashes 含字体文件的 2 次哈希（口径偏差见上文“方法”）。audit 的 child_hashes 比基线多 1，来自其内嵌 inspect 接入身份后跟踪外参依赖（子图解析次数不变）。

#### 合成闭包 N = 2：6 个动词 × CLI 冷 / MCP 首次 / MCP 热

计次来源命令：`cd rust/cadpeek_rs && cargo +1.98.0 test --no-default-features --features cli --test cli_doc_id_acceptance r1_identity_computes_once_per_request -- --nocapture`。合成闭包的宿主经组码 1 引用同目录 c1.dxf 与子目录 sub/c2.dxf（N = 2），设置 `CADPEEK_VERIFY_CONTENT=1`；每个动词独占一个 MCP 会话，“MCP 首次”与“MCP 热”为同一动词的第 1、2 次调用。每格为 identity_computes/identity_cold_paths/host_hashes/child_hashes/child_parses。

| 动词 | CLI 冷 | MCP 首次 | MCP 热 | child_parses 上限 |
|---|---|---|---|---|
| inspect | 1/0/2/2/4 | 1/0/2/2/4 | 1/0/1/2/4 | 2N，取自基线 |
| query | 1/0/2/4/2 | 1/0/2/4/2 | 1/0/2/2/0 | N |
| measure | 1/0/5/4/2 | 1/0/5/4/2 | 1/0/5/2/0 | N |
| render | 1/0/5/2/2 | 1/0/5/2/2 | 1/0/3/2/2 | N |
| audit | 1/0/6/6/6 | 1/0/7/6/6 | 1/0/7/4/4 | CLI 3N；MCP 同一场景键已由 measure 或 audit 构建过时 2N，否则 3N，取自基线 |
| diff | 1/0/4/2/2 | 1/0/4/2/2 | 1/0/3/2/2 | N（显式偏离，基线为 0） |

同一 MCP 会话先 cad_measure 再 cad_audit 时，audit 为 1/0/7/4/4（命中同一场景键，≤ 2N）；先 cad_query 再 cad_audit 时，audit 为 1/0/6/6/6（query 的场景键布局为 auto，audit 解析为具体布局名，键不同，重新构建场景，≤ 3N）。热请求的 1 次派生来自场景缓存命中路径（请求槽位为空时派生）或各动词自身的单次派生点。

#### R1 结论

R1：计次矩阵内本地达成。6 个读动词的默认路径在 CLI 冷请求、MCP 首次与热请求上都是 identity_computes == 1、identity_cold_paths == 0（N = 1 的两个样本与 N = 2 的合成闭包一致）；query 冷路径的子图重解析已消除（child_parses 2 → 1）；query、measure、render 的子图解析不超过 N（热 MCP query 与 measure 命中场景缓存时为 0），inspect 的 2N 与 audit 的 3N / 2N 与基线相同，不由身份引入；diff 的 N 次为下文的显式偏离。矩阵外的分支不全满足 identity_computes == 1 与冷路径 0，实测见下一行。

未纳入 R1 计次矩阵的分支：① query、measure、loops（measure --loops）与 audit 的 `--layout all` 逐布局构建场景，每个布局都经场景构建路径（load_scene_snapshot）直接派生，identity_computes 等于构建场景的布局数（xref_office 副本有 2 个布局，query、measure、loops、audit 依次为 2/0/4/4/2、2/0/7/4/3、2/0/7/4/3、2/0/11/6/7；合成闭包只有 1 个布局，均为 1），inspect `--layout all` 逐布局经槽位优先派生，只有第一个布局计数，为 1；② 禁用场景缓存（`CADPEEK_SCENE_CACHE_MB=0`）时场景不入缓存，同一请求内再取同键场景要重建，并经构建路径再派生一次：measure 开启磁盘缓存（`CADPEEK_MEASURE_CACHE_DIR`）的首次运行为 2（合成闭包 2/0/7/8/4），单布局 CLI 请求仍为 1，MCP 热 query 与 measure 不再命中场景缓存，child_parses 为 N 而非 0；③ `--source`：query 读取 hatch_boundary 或 proxy_definition 时，scene_ir/source.rs 的 `with_definition` 每读取一个实体定义就直接派生一次并重新解析子图（xref_office 副本的 HATCH 为 2/0/6/5/2，MCP 热请求为 2/0/6/4/1），视口 source_ref 另建 Model 布局场景、经构建路径再派生一次（xref_office 副本 ISO A3 布局的视口为 2/0/7/6/2），不读源定义的实体（如 LINE）、只列实例的句柄选择器与 measure `--source` 为 1；④ `--norm`（非全图窗口，如 0.1,0.1,0.9,0.9）：稳健 bbox 的 PreparedLayout 先按槽位优先派生（槽位为空，计 1，并多解析一遍子图），场景构建路径随后再派生一次，共 2 次（合成闭包 query、measure、measure --loops、audit 依次为 2/0/3/6/4、2/0/6/6/4、2/0/6/6/4、2/0/8/8/8），全图窗口 0,0,1,1 不计算稳健 bbox、为 1，render `--norm` 不经场景构建路径、为 1；⑤ query `--like-bbox` 经 PreparedLayout 槽位优先派生，计 1 次、冷路径 0（合成闭包 1/0/5/2/2，xref_office 副本 1/0/5/1/1）；⑥ render `.glb` 的导出直接读取文档、不经 PreparedLayout 与场景构建，请求内身份槽位为空，finalize_render_json 中的 request_doc_id_or_derive 经 drawing_snapshot_version 回退到 drawing_identity 冷路径，identity_cold_paths 为 1（合成闭包 1/1/5/4/2，xref_office 副本 1/1/5/2/1）；⑦ 隐藏的旧 CLI crop 与 pdf 不包在请求作用域（with_request_snapshot）内，写入 doc_id 时同样走冷路径（合成闭包 1/1/6/4/4）；不带 --json 的文本模式 query 显式传 --snapshot-version 时，请求开始即经冷路径校验，场景构建路径随后再派生一次（合成闭包 2/1/4/8/4）；--with-axes 与 audit --domain aec 仍为单次派生、冷路径 0，但轴网提取与 AEC 领域增强调用 PreparedLayout::prepare 另行解析子图（接入前即解析，接入后改为跟踪依赖），合成闭包 query --with-axes、diff --with-axes、audit --with-axes 与 audit --domain aec 的 child_parses 依次为 4、4、8、12。除注明 MCP 外，各组数字为 CLI 请求的 identity_computes/identity_cold_paths/host_hashes/child_hashes/child_parses（CADPEEK_VERIFY_CONTENT=1；合成闭包 N = 2，xref_office 副本 N = 1）。

diff 实测 child_parses：file_b 为 N = 1 的样本时 CLI 与 MCP 均为 1，N = 2 的合成闭包为 2（基线为 0）；file_b 无外参时为 0，file_a 的子图不解析（`cli_diff_doc_id` 的反向用例）。

diff 为求 file_b 的闭包身份需解析外参子图（每个可解析子图 1 次，结果随即丢弃），这是对 R1 第 2 条“身份派生不引入额外子图解析”的显式偏离；R1 的“每文档”指响应中输出身份的文档，diff 只输出 file_b 的身份，file_a 不派生（计 0 次）。

#### R3 结论

R3（热 MCP query）：按原文达成。N = 1 的两个样本为宿主全量哈希 2、子图哈希 1、子图解析 0；N = 2 的合成闭包为宿主 2、子图哈希 2（每个子图 1 次）、子图解析 0。

下一句只针对冷 CLI query 的子图计次（其余动词的冷 CLI 判定见下方逐动词表）：
R3 冷 CLI 子图 ≤1 未达成（实测 2：解析前读版本 + 构建后 is_current），需 stamp 快路径或按字节解析，已延后

测试中冷 CLI query“每个子图哈希 ≤ 2 次”的断言（`cli_identity_trace` 的 `query_identity_counts` 与 `cli_doc_id_acceptance` 的 `r3_hash_bounds_for_query`）是回归护栏，不是 R3 判定。

R3 CLI 子句逐动词判定（冷 CLI，`CADPEEK_VERIFY_CONTENT=1`；N = 1 与 N = 2 两组样本按子图数折算后一致；读取来源由在本地副本的全量哈希处打印调用栈逐次确认）：

| 动词 | 冷 CLI 宿主全量哈希 | 每子图全量哈希 | 判定 |
|---|---:|---:|---|
| inspect | 2 | 1 | 达成 |
| query | 2 | 2 | 未达成（子图 2 次：load_scene_snapshot 中 resolve_xrefs_tracked 解析前读子图版本 1 次，场景构建后 XrefDependencies::is_current 复核 1 次） |
| measure | 5 | 2 | 未达成（宿主 5 次：自动选布局时 load_cad_doc_cached 首次加载，load_versioned_doc_inner 解析前读版本与解析后 unchanged 各 1 次；stats_impl_with_all_opts 复用请求内文档时 load_versioned_doc 的 unchanged 1 次；load_scene_snapshot 带文档快照构建时的 unchanged 1 次；finalize_measure_json 经 load_cad_doc_cached 复用时 unchanged 1 次。子图 2 次，原因同 query） |
| render | 3（原始 5，扣除字体 2 次） | 1 | 未达成（宿主 3 次：render_file_with_labels 经 load_cached_doc 首次加载，解析前读版本与解析后 unchanged 各 1 次；finalize_render_json 经 load_cad_doc_cached 复用请求内文档时 unchanged 1 次。字体 2 次为 load_font_with_source 的读版本与 unchanged） |
| audit | 6 | 3 | 未达成（宿主 6 次：audit_impl_opts_with_gap_tol 经 load_cached_doc 首次加载 2 次，其后场景构建 load_scene_snapshot、内嵌 inspect 的 inspect_impl_with_opts、health_for_scope 与命令出口的 load_cad_doc_cached 复用请求内文档时各 unchanged 1 次；子图 3 次：场景构建的解析前读版本与 is_current 复核各 1 次，内嵌 inspect 的 build_normalized_scene_tracked 再读 1 次） |
| diff | 4 | 1 | 未达成（宿主 4 次，均为 file_b：diff_impl_opts_with_theme 在 file_b 解析前后各读 1 次版本；with_command_context 为 elicitation 经 load_cad_doc_cached 再加载 file_b，解析前读版本与解析后 unchanged 各 1 次，属既有行为；file_a 不读版本） |

#### R4 与计时（待 CI windows-latest 复测）

R4（本地 Linux）：`python3 scripts/eval/identity_spike.py relocate-check` 对 xref_office 副本与 `generate --total-mib 1` 生成的合成闭包都得到 relocated_equal = true、child_edit_changed = true、revert_restored = true；`cli_doc_id_acceptance` 在 xref_office 副本与 N = 2 合成闭包（含子目录外参）上对 6 个动词得到同样结论。整体移到另一目录或盘符的 Windows 结论待 CI windows-latest 复测。

R2：本地没有 windows-latest 数据，结论仍为待 CI windows-latest 复测。下表为本地 Linux debug 构建的 `identity_spike.py run --verb query --runs 10 --warmup 2` 结果（CLI 为冷进程，MCP 为同一服务进程的热请求），只供参考，不作 R2 判定；MCP 热请求的 total_us p50 只有数百微秒到约 2 毫秒，比值只反映本地 debug 构建，不外推到 windows-latest release 构建。

| 闭包 | 模式 | CADPEEK_VERIFY_CONTENT | identity_us p50 / p90 | total_us p50 / p90 | identity_p50_ratio |
|---|---|---|---:|---:|---:|
| 1 MiB | CLI | 未设置 | 491.5 / 530.4 | 24271 / 24846 | 0.0203 |
| 1 MiB | CLI | 1 | 697 / 878.5 | 24494.5 / 25428.8 | 0.0285 |
| 1 MiB | MCP | 未设置 | 59 / 91.3 | 256.5 / 353.7 | 0.23 |
| 1 MiB | MCP | 1 | 222.5 / 508.2 | 424 / 921.2 | 0.5248 |
| 8 MiB | CLI | 未设置 | 2181 / 2332.5 | 48039.5 / 51676.2 | 0.0454 |
| 8 MiB | CLI | 1 | 4017.5 / 4456 | 50112 / 52430.5 | 0.0802 |
| 8 MiB | MCP | 未设置 | 66.5 / 76.9 | 286 / 356 | 0.2325 |
| 8 MiB | MCP | 1 | 1750.5 / 2110.3 | 2058 / 2460 | 0.8506 |
