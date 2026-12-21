# exp/agent-compiler · Agent A/B 评测（阶段 0）

本目录只放评测用的东西，不进发布包。它要回答的问题只有一个：

> **让 AI 写 JS 代码调用 `cad` 接口，是否比现在调用 MCP 工具，在真实 2D 任务上更准、更省？**

在这个问题有数据之前，不在二进制里内嵌任何 JS-VM（见 #244）。

## 三层对比

| 层 | 比什么 | 工具 | 通过条件 |
| :--- | :--- | :--- | :--- |
| 1. 不能退步 | 新分支（feature 关闭）对比 v11.6.0 的只读命令输出 | `json_parity.py`（严格逐键）+ `scripts/golden_parity_gate.py`（渲染 SSIM） | `json_parity` 全部 SAME |
| 2. Agent A/B | 同一批任务：`mcp_core` 臂 vs `code_js` 臂 | `scripts/eval/agent_task_eval.py --arm ...` | 见下方「预先登记的判定规则」 |
| 3. 资源 | 二进制体积、单次延迟、峰值内存 | `json_parity.py` 报告里的 `*_sec` / `*_rss_mb` | 只在阶段 2 才有意义 |

### 为什么第 1 层不能只用 golden_parity_gate
`golden_parity_gate.py` 只比实体/文字/标注计数和渲染 SSIM≥0.99。拿 v11.2.1 对 v11.6.0 基线去 verify，**同样 2/2 通过**，它证明不了“行为没变”。
`json_parity.py` 逐键比较规范化后的 JSON，只剔除计时和构建身份字段：
- 正对照：v11.6.0 vs v11.6.0 → 15/15 SAME（同时说明输出是确定的）
- 负对照：v11.2.1 vs v11.6.0 → 15/15 DIFF

## 基线（老程序）

```bash
OLD=$(scripts/eval/agent_ab/fetch_baseline.sh)       # 下载 v11.6.0 并校验 SHA256SUMS + baseline.lock.json
NEW=<GitHub Actions 产出的新分支二进制>
python3 scripts/eval/agent_ab/json_parity.py --old "$OLD" --new "$NEW" --report .oracle_eval/parity/report.json
```

本机不编译；新分支的二进制从 CI artifact 下载（见仓库 AGENTS.md §3）。

## Agent A/B

```bash
COMMON="--cli $OLD --repeats 3 --max-tokens-per-run 2000000"
# Claude（claude 命令行；--bare 需要环境里有 ANTHROPIC_API_KEY 或 ANTHROPIC_AUTH_TOKEN）
python3 scripts/eval/agent_task_eval.py --backend claude-cli --model <m> --bare $COMMON                 # A 臂：MCP
python3 scripts/eval/agent_task_eval.py --backend claude-cli --model <m> --bare $COMMON --arm code_js  # B 臂：JS
# DeepSeek 等 OpenAI 兼容模型（pi 命令行；每次运行用一次性 agent 目录，不加载用户扩展/技能/上下文文件）
python3 scripts/eval/agent_task_eval.py --backend pi-cli --model jet-hub/buddy/deepseek-v4.1-flash $COMMON
python3 scripts/eval/agent_task_eval.py --backend pi-cli --model jet-hub/buddy/deepseek-v4.1-flash $COMMON --arm code_js
# 新增 11 题：加 --tasks tests/fixtures/eval_agent_ab_tasks.jsonl
```

- pi 后端无法把 bash 限制为只能跑 `node`，绕过行为由 `bypass_calls` 检测并判失败；也没有预算参数，网关通常不报价格（`cost_usd` 为空）。

- `cad.mjs` 是 CLI 的薄封装，`cad.d.ts` 是 AI 看到的全部接口说明。它们同时是未来内嵌 `require("cad")` 的契约草案：如果真要内嵌，必须实现同样的函数和语义，A/B 结果才可比。
- 两个臂用同一个二进制、同一批任务、同一个判分器（ezdxf 真值）。B 臂多做的只有一件事：在脚本里过滤数据。
- 在线跑会花 API 费用，不属于 CI，只能人工触发。

## 任务库

- 已有 30 题：`tests/fixtures/eval_agent_tasks.jsonl`（T1–T8：元数据、标注、空间查询、标题栏、算量、审图、改图、套图一致性），都有 ezdxf 真值。
- 新增 11 题：`tests/fixtures/eval_agent_ab_tasks.jsonl`，补现有题库测不到、而 #244 声称收益最大的场景：
  - 参数化新建（C01–C04：法兰、柱网、双线墙房间、轴网+标注）
  - 改参数后受保护几何不变（Z01–Z03，即 L2-Z）
  - 几何废图审查（A01–A03：未闭合房间、重复线、假尺寸；图纸由 `gen_fixtures.py` 确定性生成）
  - 多步改图（M02）
  - 真值全部来自构造（题面写死了每个数），判分器 `dxf_checks.py` 用 ezdxf 读 AI 的输出图，不用本项目 CLI 自证。
  - 运行：`agent_task_eval.py --tasks tests/fixtures/eval_agent_ab_tasks.jsonl ...`
- **判分器对照**：`validate_tasks.py` 给每道题造一份正确答案和一份错误答案，正确的必须通过、错误的必须被拒。v11.6.0 上 11/11 正常。
- 仍是草案的 5 题：`gap_tasks.draft.jsonl`（大图 L01–L04 需要不依赖本项目的独立真值；M01 需要房间面积真值），runner 不加载。

## 试跑记录（2026-12-21，每格 1 次，只验证流程，不作结论）

| 题目 | Claude（claude-opus-5）MCP | Claude JS | DeepSeek v4.1 flash MCP | DeepSeek JS |
| :--- | :--- | :--- | :--- | :--- |
| L4-DEV-003 数 TEXT（含冻结图层） | ✗ 9 次调用，超出旧 token 上限 | ✗ 直接读 DXF 原文（bypass），答 24 | ✗ 8 次调用，答 24 | ✗ 13 次调用，答 24 |
| L4-AB-C01 从零画法兰 | ✓ 2 次调用 | ✓ 13 次调用（3 次被拒） | ✓ 2 次，单轮峰值 16.4k token | ✓ 6 次，单轮峰值 7.0k token |

- L4-DEV-003 在两个模型、两种方式下 **4/4 全错**，答案都是 24（真值 25，冻结图层上那条默认不返回）。这是产品的可发现性问题，不是方式差异，需要单独跟进。
- 试跑同时暴露并修复了 5 个评测流程问题：个人配置污染、权限白名单失效、事件解析崩溃、缺原始记录、bypass 误判 `cd … && node -e …`。

## 预先登记的判定规则（跑之前写死，跑完不改）

运行条件（试跑后补充）：
- 必须加 `--bare`。不加时，用户全局的 CLAUDE.md 和钩子会被带进两组运行；实测一个字的回复，费用从 $0.0016 涨到 $0.124（约 76 倍），还会注入与评测无关的个人规则。
- 两组都强制 `--permission-mode dontAsk`，防止用户设置里的 bypassPermissions 让工具白名单失效。
- code_js 组如果绕过 `cad.*` 直接读图纸文件（Read 工具、`cat`/`grep` 图纸、脚本里用 `fs` 读 .dxf/.dwg），该次运行判失败（`bypass_calls`）。理由是内嵌 VM 只会暴露 `cad.*`，不会有这些捷径。试跑中就出现过一次：直接读 DXF 原文，答错。
- 上下文消耗看 `peak_context_tokens`（单轮最大上下文）。`tokens_mean` 是各轮输入累加（含缓存读取），多轮调用会被重复计算，只作参考。A/B 运行时 `--max-tokens-per-run` 设为 2000000，不让这个累加值提前截断运行。

在 ≥2 个模型、每题 ≥3 次重复的条件下，满足任一条，才进入阶段 2（内嵌 VM）：
1. `code_js` 准确率比 `mcp_core` 高 ≥10 个百分点，且两者的 bootstrap 95% 区间不重叠；
2. 准确率不低于 `mcp_core`，且平均 token 降低 ≥50%。

都不满足，就不内嵌，改为把收益直接做进现有 MCP（`--summary`、输出限额、多错误诊断）。

## 阶段 0 顺手发现的事实（v11.6.0）

- `query --type NOPE_TYPE` 返回 `ok: true` 且不报错：未知实体类型被静默接受。
- `annotate --create` 的 layer 少写 `color` 时报 `drawing: missing field 'color'`：没说是哪个对象，hint 却是和此事无关的“互斥过滤参数”。
- `query --type TEXT` 在 torture_master.dxf 上返回 24 条，ezdxf 真值是 25 条（冻结图层上那条默认不返回）。L4-DEV-003 正是考这个。
- `annotate --create` 已经支持 `operations`（`offset`、`snap: endpoint/perpendicular`），即已有一部分声明式相对定位。#244 里“声明式可编辑 0%”的说法没有把这部分算进去。
