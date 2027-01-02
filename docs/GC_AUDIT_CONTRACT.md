# GC Audit Contract — 只读架构 GC 审计合同

> **Status:** active · **Owner:** @daugf2527 · **Last verified:** 2027-01-01 · **Applies to:** v14.0.0

> 适用对象：人类评审与所有 AI 代理。工具：`scripts/audit/gc_scan.py`；周期运行：`.github/workflows/gc-audit.yml`；
> 首个基线：[`GC_AUDIT_BASELINE_20270101.md`](GC_AUDIT_BASELINE_20270101.md)。

## 1. 背景

仓库在短时间内持续大量净增代码，巨型文件（`rich_ir/normalize.rs`、`batch_frames.rs`、`aec_rooms.rs`、`topology.rs`、
`pdf_ingest.rs` …）越长越大；同时大量“换个名字再写一遍”的 helper（如 `block_child_layer_effect` / `child_layer_effect` /
`block_child_shown`）逐字不同，精确克隆工具（jscpd）几乎看不到它们。GC 审计的目标是**持续、只读地找出可以净删的重复与膨胀**，
把清理拆成小而可验证的 PR，并用棘轮保证只减不增。

## 2. 角色：GC Auditor（只读）

| 项 | 约定 |
|---|---|
| 权限 | 只读。可以运行 `gc_scan.py`、读代码、查引用、跑已有测试；**不得修改、暂存、提交任何代码，不得开清理 PR**。 |
| 产出 | 每轮最多 **3** 个 GC 提案（proposal），以 Issue 评论或审计报告的形式提交；超过 3 个的信号留到下一轮。 |
| 输入 | `gc_scan.py` 的 JSON / Markdown（每周工作流 artifact `gc-audit-<run_id>`，或本地运行结果）。 |
| 节奏 | 每周一次（`gc-audit.yml` 定时）；也可 `workflow_dispatch` 手动触发。 |
| 执行者 | 提案被认领后由**另一个**角色（开发者/代理）按第 4 节开清理 PR；Auditor 不兼任执行者。 |

`gc-audit.yml` 本身也受同一约束：`permissions: contents: read`，不写回仓库、不提交、不开 PR，只上传 artifact 并写
`GITHUB_STEP_SUMMARY`，并在最后断言工作区未被改动。

## 3. 提案格式（4 个必填字段）

每个提案必须完整填写以下 4 个字段，缺一即视为无效（`gc_scan.validate_candidate` 机械校验）：

1. **`evidence`** — 精确的 `file:line`（或 `file:start-end`）列表，指向被删除/合并的每一处定义或克隆片段。
2. **`est_net_deleted_lines`** — 估计的非测试净行数变化，**必须 ≤ 0**（整数；扫描器给的是上界估计，Auditor 需按实际方案修正）。
3. **`behavior_invariant_check`** — 清理前后必须保持逐字相等的可观测行为：例如同一批 `tests/fixtures` 的
   `inspect` / `measure` / `render` JSON 哈希、函数返回值真值表、受影响的全部调用点。不得保留 `TODO` 占位。
4. **`regression_test_commands`** — 可直接执行的回归命令（`cargo test --manifest-path … --lib <test>`、
   `cargo test … --test <file> <test>`、`.venv/bin/pytest …`），最后固定包含
   `python3 scripts/ci/verify_architecture_gates.py --phase p2`。

**明确禁止的“膨胀式 GC”**：以新 trait、trait object、framework、plugin system、abstraction layer 或任何
“generalization / 泛化 / 抽象层”为手段来“消除重复”。允许的手段只有：删除死代码、内联薄包装、让调用方复用**已存在**的
helper、把选项阶梯收敛成已有的单一入口。提案的 `title` / `plan` / `behavior_invariant_check` 出现上述手段即判违约。

## 4. 清理 PR 门禁（执行提案时）

| 门禁 | 要求 |
|---|---|
| 范围 | 一个 PR 只执行一个提案；只触碰 `evidence` 列出的文件、它们的调用点与对应测试。 |
| 净行数 | **非测试净行数 ≤ 0**（见下方命令）。新增的回归测试单独列出，不计入但必须存在。 |
| 行为不变 | PR 描述贴出第 3 节 `behavior_invariant_check` 的实测结果（哈希/真值表对比），不是口头保证。 |
| 回归 | `regression_test_commands` 全部在 CI（`ci.yml`）通过；本地只跑 AGENTS.md 允许的单目标命令。 |
| 反膨胀 | 不新增 trait / framework / 泛化层；不新增公开 API；不改输出字段。需要改公开面或路线时先开 Issue 讨论。 |
| 报告 | 按 AGENTS.md §4.6 分列 Fixed / Unfixed / Upstream Limitations / Measured Scope。 |

非测试净行数的统一口径：

```bash
git diff --numstat origin/main...HEAD -- . \
  ':(exclude)tests/**' ':(exclude)**/tests/**' ':(exclude)**/tests.rs' \
  ':(exclude)**/*_tests.rs' ':(exclude)**/*_test.rs' ':(exclude)docs/**' \
  | awk '{a += $1; d += $2} END {print a - d}'   # 必须 <= 0
```

> 当前该门禁由评审执行；把它接进 `ci.yml` 需要单独 PR（本合同的引入 PR 刻意不改 `ci.yml`，避免与在途修复冲突）。

## 5. 棘轮（Ratchet）

- 每个清理 PR 合入后，下一轮 Auditor 重新运行 `gc_scan.py`，生成新的 `docs/GC_AUDIT_BASELINE_<YYYYMMDD>.md`，
  并与上一份基线的“棘轮起点”表逐项比较：非测试 LOC、巨型文件数、最大单文件 LOC、Signal C Top-15 可删行合计、
  Signal B 克隆数 **只允许持平或下降**；上升必须在报告中点名来源 PR。
- `gc_scan.py --md-out` 产出的是原始报告，**不带文档身份证**。把它落库成 `docs/GC_AUDIT_BASELINE_<YYYYMMDD>.md` 时，
  须在标题下方补一行身份证（格式与填写规则见 `scripts/ci/verify_docs_identity.py`，`Last verified` 填落库核对当天、
  `Applies to` 填当前 `package.json` 版本），不得登记进 `scripts/ci/docs_identity_baseline.txt`——
  否则文档身份证门禁会报 `[DOC-ID-MISSING]` / `[DOC-ID-BASELINE]`。
- 扫描阈值（Jaccard 0.6、包含率 2/3、jscpd `--min-lines 20 --min-tokens 120`、巨型文件 3000 行）**只许收紧不许放宽**；
  收紧时在新基线里同时记录新旧阈值下的数字，避免“改尺子冒充进步”。
- 已确认的假阳性（例如前缀相同但解码不同记录类型的 `decode_0c13_*`）记入基线的分诊表，后续轮次不再提名。

## 6. 三路信号定义

| 信号 | 定义 | 确定性 |
|---|---|---|
| A. Heat × Size | HEAD 提交时间往前 `--days`（默认 14）天内，非合并、非无父提交触达次数 × 非测试 LOC（`rust/**/*.rs`，跳过 `tests/`、`benches/`、`tests.rs`、`*_tests.rs`、`*_test.rs`，剔除 `#[cfg(test)]` 项，只计非空行）。 | 锚定 HEAD 时间而非墙钟；同一 HEAD 结果恒定。浅克隆会在报告里告警。 |
| B. Exact Clones | 可选的 `jscpd --min-lines 20 --min-tokens 120 --format rust` JSON 报告（或 `--jscpd-report` 现成报告），路径归一到仓库相对路径，按（行数↓、token↓、路径、起始行）排序。 | 工具缺失/失败时输出 `{"status": "skipped", "reason": …}`，不报错、不中断。 |
| C. Semantic Near-Dup Names | 非测试 `fn` 名按 snake_case/camelCase 分词、去停用词（get/set/is/has/with/for/to/from/by/in/of/on/at/as/and/or/into/try/do/new …）与纯数字；两两比较：Jaccard ≥ 0.6，或共享 ≥ 2 个 token 且覆盖较短名字 ≥ 2/3；共享 token 中至少 1 个不是泛词（出现在 > 1% 函数名中）。只比较跨文件的函数，或同一巨型文件内部的函数；星形聚类（每个成员都直接与中心相似）避免链式串联。 | 输入按（路径、行号）排序，输出 JSON `sort_keys`，无时间戳。 |

**已知局限**：Signal C 只看名字，抓不到“名字完全不同但逻辑重复”的 helper（例如 `layer_effect_for_extents` 与
`block_child_shown`）；`est_removable_loc` 是“只保留最长实现”的上界。二者都需要 Auditor 用 `find_references`、调用图和
逐行 diff 补证，扫描器给的是线索，不是结论。

## 7. 运行方式

```bash
# 本地（只读；缺 jscpd 时 Signal B 自动 skipped）
python3 scripts/audit/gc_scan.py --json-out /tmp/gc_scan.json --md-out /tmp/gc_scan.md
# 复用现成的 jscpd 报告
python3 scripts/audit/gc_scan.py --jscpd-report /path/to/jscpd-report.json --md-out /tmp/gc_scan.md
# 单元测试（离线）
python3 -m unittest tests/test_gc_scan.py
```

JSON 顶层字段：`schema_version`、`tool`、`read_only`、`head`、`params`、`totals`、`giant_files`、
`signal_a_hotspots`、`signal_b_exact_clones`、`signal_c_semantic_clusters`、`top_candidates`。
`top_candidates` 每项含 `rank`、`source`、`title`、`evidence`、`est_net_deleted_lines`、`behavior_invariant_check`、
`regression_test_commands`、`forbidden`。
