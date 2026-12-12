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
