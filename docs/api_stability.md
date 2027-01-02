# cad_eval API 稳定性与弃用政策

> **Status:** active · **Owner:** @daugf2527 · **Last verified:** 2026-12-30 · **Applies to:** v13.5.0

用户和 AI 都在 `cad_eval`（MCP）/ `maiyulao-cad eval`（CLI）上写脚本。本文说明哪些接口是稳定承诺、怎样弃用和移除，以及版本号怎样随之变化。接口清单以机器可读的 [`api_surface.json`](./api_surface.json) 为准，CI 门禁 [`scripts/ci/verify_api_stability.py`](../scripts/ci/verify_api_stability.py) 每次提交都会核对代码、`cad.dts()`、CHANGELOG 与面向 AI 的文档是否和它一致。

## 1. 接口分级

| 级别 | 范围 | 承诺 |
|---|---|---|
| 稳定（stable） | `api_surface.json` 中 `stable` 列出的 `cad.*` 顶层导出及其在 `cad.dts()` 中的签名；未隐藏的 CLI 子命令及其 `--help` 列出的参数、退出码 `0/1/2`；MCP 工具 `cad_eval` 的名称与 `inputSchema`；`--json` / `cad.*` 返回结果中已发布字段的名称、类型和含义；`reason_codes` 已发布原因码的含义 | 同一大版本内不删除、不改名、不改变含义。只做向后兼容的扩展：新增可选参数、新增字段、新增原因码 |
| 实验（experimental） | `api_surface.json` 中 `experimental` 列出的接口，以及 `cad.dts()` 中标注 `@experimental` 的成员 | 可在次版本中调整或移除，但须在 CHANGELOG 写明并给出替代做法 |
| 内部（internal） | 隐藏的 CLI 子命令与参数、VM 原生方法（`NATIVE_METHODS`）、`scripts/eval/` 评测脚本、Web UI 内部接口、`message` / `hint` 等说明文案、字段顺序、浮点末位、耗时与内存 | 不作承诺，可随时调整 |

新增公开接口时必须在 `api_surface.json` 的 `stable` 或 `experimental` 中登记，否则门禁报 `API-UNREGISTERED`。不确定是否长期保留的接口先登记为 `experimental`。

## 2. 版本号联动（语义化版本）

- **修订版 `X.Y.Z+1`**：只修复缺陷，不改变稳定接口的形状。修复使结果从错误变为正确（例如面积、文字）不算破坏性变更，但须在 CHANGELOG 写明影响。
- **次版本 `X.Y+1.0`**：新增接口、新增字段、公告弃用、调整实验接口、移除内部接口。
- **大版本 `X+1.0.0`**：才可以移除或改变稳定接口的含义。门禁要求 `removed` 中稳定接口的 `version` 必须是 `X.0.0`（`API-BREAKING-MINOR`）。

## 3. 弃用流程

1. **公告**（次版本即可）：
   - 在 `api_surface.json` 的 `deprecated` 中登记 `kind`、`name`、`since`（公告版本）、`removal`（最早可移除的大版本，必须是 `since` 之后的 `N.0.0`）、`replacement`、`migration` 和 `changelog_ref`。
   - `cad.*` 顶层导出须在 `compiler.d.ts`（即 `cad.dts()`）的声明注释中加 `@deprecated since X.Y.Z, removal N.0.0; use <替代接口>`。门禁核对两处版本一致（`API-DTS-DEPRECATED`）。类成员也可加同样格式的标注。
   - CHANGELOG 中 `since` 版本的小节（尚未发布时写在 `[Unreleased]`）点名该接口并给出迁移写法，门禁检查 `changelog_ref` 是否出现（`API-CHANGELOG`）。
2. **保留期**：公告后接口行为保持不变，至少保留到 `removal` 指定的大版本；建议公告后再经过至少两个次版本发布。提前删除会触发 `API-REMOVED-EARLY`。
3. **移除**（大版本）：删除代码，把条目从 `deprecated` 移到 `removed` 并写明 `version`。CHANGELOG 该版本小节须带破坏性变更标记（`Breaking` 或“升级前请检查调用方式”）并给出迁移路径。
4. **文档同步**：已移除接口在 SKILL、`llms-install.md`、README 中只能出现在写明“已移除 / removed”或移除版本号的迁移说明行里；`cad.<name>(` 必须是现存导出（`API-DOC-SYNC`）。

稳定接口如果未经弃用就从代码中消失，门禁报 `API-STABLE-REMOVED`。

## 4. 迁移说明写法

CHANGELOG 与 `migration` 字段按“旧写法 → 新写法 → 差异”书写，例如：

> `cad.schema()` 已于 13.0.0 移除。改用 `cad.dts()` 读取 TypeScript 声明；返回值由 JSON Schema 变为 `.d.ts` 文本。

## 5. 当前登记

- 已弃用：输出字段 `needs_oda_fallback`、`oda_fallback_reason`（11.0.0 公告，改用 `degraded` / `degraded_reasons`，最早 14.0.0 移除）。
- 已移除：13.0.0 的 `cad.schema()`、`maiyulao-cad schema`、`mcp --profile` 与旧 JSON MCP 工具；13.5.0 的 16 个隐藏旧 CLI 子命令（内部接口）。完整清单与替代写法见 [`api_surface.json`](./api_surface.json)。

## 6. 本地检查

```bash
python3 scripts/ci/verify_api_stability.py
python3 -m unittest tests/test_api_stability_gate.py
```
