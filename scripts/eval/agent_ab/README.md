# CAD Agent 任务评测

以[四类任务的职责与验收标准](../../../docs/agent_requirements.md)为准。内核计算、接口传递和 AI 完成任务分开验收。这里的 L4 跑分只覆盖题库中有明确判分器的部分。报告要注明版本、构建类型、语料、后端、模型、预算和重复次数。独立盲测、带上下文的现场试验和脚本回放分开列出。

## 现有入口

内嵌 JS 已可用。在线默认走 `--arm compiler`，由 `claude-cli` 或 `pi-cli` 调用 `cad_eval`。接口优先读取二进制的 `eval --dts`。`code_js` 是 Node 对照组。`mcp_core` 仅支持历史录制回放。当前回放不能重建编译器会话和改图产物。

在仓库根目录运行以下离线检查。将 `CAD_BIN` 指向待测二进制，Python 环境需要 ezdxf 和 pytest。

```bash
PYTHONPATH=scripts/eval python3 -m pytest -q tests/test_agent_task_eval.py tests/test_eval_agent_tasks.py tests/test_agent_ab_tasks.py
python3 scripts/eval/agent_ab/validate_tasks.py --cli "$CAD_BIN"
python3 scripts/eval/agent_task_eval.py --backend replay --arm mcp_core \
  --replay-dir tests/fixtures/agent_task_replay --task-ids L4-DEV-001,L4-DEV-002,L4-DEV-003 --repeats 2
```

回放数据为手工构造，只用于验证评测程序。在线运行会消耗模型额度，需手动触发。下例使用已配置的 Claude CLI、环境凭证和模型名。每轮从独立目录开始。对照实验固定二进制、模型、预算和任务集。

```bash
python3 scripts/eval/agent_task_eval.py --backend claude-cli --arm compiler --bare \
  --model "$MODEL" --cli "$CAD_BIN" --task-ids L4-DEV-023,L4-DEV-024,L4-DEV-025,L4-DEV-026 --repeats 3
```

## 怎么读结果

- 默认题库 `tests/fixtures/eval_agent_tasks.jsonl` 共 30 题。T7 四道改图题先固定原文件摘要，再用 ezdxf 按指定替换构造预期。检查单位、模型空间、布局和块内的图元标签、所属块及重复次数。检查范围不含完整的表、字典和视觉等价性。重新编码也可能触发差异，需保留样本复核。
- T7 的 `runs.jsonl` 分开记 `drawing_ok` 和 `answer_ok`，两项都对且满足运行约束才算成功。旧版只比文字集合，旧分数不能直接横比。其余题按各自的答案或产物规则判分。
- `summary.json` 中 `accuracy_mean` 是各题平均正确率的均值。`pass_power_k` 是每题恰好运行 k 次且次次成功的题目占比，k 等于 `repeats`。出现缺次或重复序号时返回 null。失败与超预算不移出分母，基础设施错误另计 `infra_error_runs`。只跑一次无法说明稳定性。
- 通过 `--tasks tests/fixtures/eval_agent_ab_tasks.jsonl` 选择另外 11 题，涵盖新建、受保护几何、审图与多步改图。`validate_tasks.py` 用正确和错误样本检查判分器。另有 5 道草案留在 `gap_tasks.draft.jsonl`，不进入正式统计。
- 四态执行结果、是否应当拒绝、首轮纠正和歧义澄清仍需专项记录。当前 L4 汇总不能替代这些检查，也不能代表跨行业盲测。

## 历史实验

以下保留 v11.6.0 的试跑和预登记规则，供追溯。旧的内嵌 VM 决策条件已结束。比较旧版 JSON 可使用 `fetch_baseline.sh` 和 `json_parity.py`，后者会排除计时和构建身份字段。渲染相似度另用 `scripts/golden_parity_gate.py`。

### 试跑记录（2026-12-21，每格 1 次，只验证流程，不作结论）

| 题目 | Claude（claude-opus-5）MCP | Claude JS | DeepSeek v4.1 flash MCP | DeepSeek JS |
| :--- | :--- | :--- | :--- | :--- |
| L4-DEV-003 数 TEXT（含冻结图层） | ✗ 9 次调用，超出旧 token 上限 | ✗ 直接读 DXF 原文（bypass），答 24 | ✗ 8 次调用，答 24 | ✗ 13 次调用，答 24 |
| L4-AB-C01 从零画法兰 | ✓ 2 次调用 | ✓ 13 次调用（3 次被拒） | ✓ 2 次，单轮峰值 16.4k token | ✓ 6 次，单轮峰值 7.0k token |

- L4-DEV-003 在两个模型、两种方式下 **4/4 全错**，答案都是 24（真值 25，冻结图层上那条默认不返回）。这是产品的可发现性问题，不是方式差异，需要单独跟进。
- 试跑同时暴露并修复了 5 个评测流程问题：个人配置污染、权限白名单失效、事件解析崩溃、缺原始记录、bypass 误判 `cd … && node -e …`。

### 预先登记的判定规则（跑之前写死，跑完不改）

运行条件（试跑后补充）：
- 必须加 `--bare`。不加时，用户全局的 CLAUDE.md 和钩子会被带进两组运行；实测一个字的回复，费用从 $0.0016 涨到 $0.124（约 76 倍），还会注入与评测无关的个人规则。
- 两组都强制 `--permission-mode dontAsk`，防止用户设置里的 bypassPermissions 让工具白名单失效。
- code_js 组如果绕过 `cad.*` 直接读图纸文件（Read 工具、`cat`/`grep` 图纸、脚本里用 `fs` 读 .dxf/.dwg），该次运行判失败（`bypass_calls`）。理由是内嵌 VM 只会暴露 `cad.*`，不会有这些捷径。试跑中就出现过一次：直接读 DXF 原文，答错。
- 上下文消耗看 `peak_context_tokens`（单轮最大上下文）。`tokens_mean` 是各轮输入累加（含缓存读取），多轮调用会被重复计算，只作参考。A/B 运行时 `--max-tokens-per-run` 设为 2000000，不让这个累加值提前截断运行。

在 ≥2 个模型、每题 ≥3 次重复的条件下，满足任一条，才进入阶段 2（内嵌 VM）：
1. `code_js` 准确率比 `mcp_core` 高 ≥10 个百分点，且两者的 bootstrap 95% 区间不重叠；
2. 准确率不低于 `mcp_core`，且平均 token 降低 ≥50%。

都不满足，就不内嵌，改为把收益直接做进现有 MCP（`--summary`、输出限额、多错误诊断）。

### 阶段 0 顺手发现的事实（v11.6.0）

- `query --type NOPE_TYPE` 返回 `ok: true` 且不报错：未知实体类型被静默接受。
- `annotate --create` 的 layer 少写 `color` 时报 `drawing: missing field 'color'`：没说是哪个对象，hint 却是和此事无关的“互斥过滤参数”。
- `query --type TEXT` 在 torture_master.dxf 上返回 24 条，ezdxf 真值是 25 条（冻结图层上那条默认不返回）。L4-DEV-003 正是考这个。
- `annotate --create` 已经支持 `operations`（`offset`、`snap: endpoint/perpendicular`），即已有一部分声明式相对定位。#244 里“声明式可编辑 0%”的说法没有把这部分算进去。
