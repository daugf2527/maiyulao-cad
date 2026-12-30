# 项目治理（Governance）

> **Status:** active · **Owner:** @daugf2527 · **Last verified:** 2026-12-30 · **Applies to:** v13.5.0

本文件是 `maiyulao-cad` 角色、审查权、发版权与关键决策归属的**单一事实源**。
`.github/CODEOWNERS` 里出现的每个账号都必须在下方「当前名单」中登记，
`scripts/ci/verify_architecture_gates.py --phase p2` 会机械校验这一点，并在巴士因子不达标时打印提示。

- 行为准则：[`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md)
- 安全漏洞私报：[`SECURITY.md`](SECURITY.md)
- 贡献流程与工程门禁：[`CONTRIBUTING.md`](CONTRIBUTING.md)
- 发版操作手册：[`docs/release_and_marketplace_sync.md`](docs/release_and_marketplace_sync.md)

## 1. 角色梯队与晋升标准

| 角色 | 权限 | 晋升条件（全部满足） |
|---|---|---|
| `contributor` 贡献者 | 提 Issue / PR | 无门槛，遵守行为准则即可 |
| `reviewer` 审查者 | 被 CODEOWNERS 指派为某目录的必审人；可 Approve | 近 6 个月在该目录合入 ≥ 5 个非琐碎 PR；有 ≥ 3 次被采纳的审查意见；熟悉 `CONTRIBUTING.md` 门禁；由一名维护者提名、所有者同意 |
| `maintainer` 维护者 | 仓库 Write/Maintain：合入 PR、管理 Issue 与标签、重跑 CI | 担任审查者 ≥ 3 个月且覆盖 ≥ 2 个目录；无绕过 CI 合入记录；由所有者提名并在公开 Issue 公示 7 天无异议 |
| `releaser` 发布者 | 推 `vX.Y.Z` 标签、批准 `pypi` 环境部署、派发 `release.yml` / `mcp-registry.yml` | 已是维护者；在所有者陪同下按发版手册完整走通 ≥ 1 次（含 `sync_versions.py --check --require-tag-match`） |
| `owner` 所有者 | 仓库 Admin、渠道账号与密钥、下方「保留决策」 | — |

- 晋升、降级都以公开 Issue（标签 `governance`）记录，合入本文件名单变更即生效。
- 连续 6 个月无审查/合入活动的审查者、维护者转为荣誉成员（移出名单与 CODEOWNERS），回归后可直接恢复。
- 合入规则：任何 PR 需至少 1 名对应目录的审查者批准且 CI 全绿；作者不能批准自己的 PR。

## 2. 当前名单

<!-- governance-roster:begin -->
| GitHub | 角色 | 负责目录 | 备注 |
|---|---|---|---|
| @daugf2527 | `owner` | 全仓 | 当前唯一合入人与发布者 |
<!-- governance-roster:end -->

巴士因子目标（#1215 验收口径）：

- 常规目录（`rust/`、`src/`、`web/`、`tests/`、`docs/`）至少 **2 名非所有者**审查者覆盖；
- 至少 **1 名非所有者** `releaser` 能按发版手册独立完成一次发版。

现状未达标：名单中尚无非所有者审查者与发布者。候选人提名与授权由所有者在 #1215 下拍板后，
在上表追加一行，并在 `.github/CODEOWNERS` 对应目录行追加同一账号（两处必须同时改，门禁会校验）。

## 3. 代码审查分流

`.github/CODEOWNERS` 按目录拆分（GitHub 取**最后一条**匹配规则）：
Rust 内核与插件、Python 绑定、Web 查看器、测试夹具、文档、CI/发版与打包各占一段。
新增审查者只需在对应段落追加账号；发版相关路径（`.github/workflows/`、`scripts/ci/`、打包与安装器、版本清单）
只能指派 `releaser` 或 `owner`。

## 4. 发版与渠道账号备份

发版主流程全部在 GitHub Actions 内完成，不依赖个人电脑：

| 渠道 | 凭据形态 | 主操作者 | 备份操作者 |
|---|---|---|---|
| GitHub Release / 标签 / Actions | 仓库权限 | @daugf2527 | 待指定 |
| PyPI | OIDC Trusted Publisher（`pypi` 环境，免密） | @daugf2527 | 待指定（需加入 `pypi` 环境审批人） |
| Official MCP Registry | GitHub OIDC（免密） | @daugf2527 | 待指定 |
| npm / crates.io / WinGet / Docker Hub | 仓库 Secrets（`NPM_TOKEN`、`CARGO_REGISTRY_TOKEN`、`WINGET_TOKEN`、`DOCKERHUB_*`） | @daugf2527 | 待指定（备份人无需知道明文，只需能触发工作流） |
| 魔搭、腾讯 SkillHub、Cursor 等人工后台 | 个人账号 | @daugf2527 | 待指定（需在各平台添加协作者或组织账号） |

规则：

- 密钥只存仓库/环境 Secrets，不在任何文档、Issue 或聊天中出现；轮换由所有者执行。
- 备份发布者通过「触发工作流 + 环境审批」发版，不持有渠道密钥明文；人工后台渠道应改为组织/协作者账号，避免单人持有。
- 每个大版本至少由备份发布者主导一次发版（所有者旁观），以验证流程可独立执行。

## 5. 缺席与代理

- 所有者或维护者预计离开 ≥ 7 天，应在固定 Issue 中登记时间段与代理人。
- 未登记且对必审 PR 超过 7 天无响应：同目录其他审查者可代为批准；超过 14 天无响应：任一维护者可代为合入常规修复（不含发版、许可、架构变更）。
- 安全漏洞（`SECURITY.md` 渠道）期间所有者不可达：任一 `releaser` 可发布仅含安全修复的补丁版本，事后在 Issue 中补记。
- 所有者长期不可达（≥ 60 天）时，保留决策冻结，不由代理人做出。

## 6. 保留决策（仅所有者）

以下事项由所有者 @daugf2527 决定，其他人可在公开 Issue 中提出建议：

- 许可证变更与 AGPL-3.0-only 之外的闭源商业授权（联系方式见 `CONTRIBUTING.md`）；
- 项目名称、商标与品牌（含「卖鱼佬看图王」与 `maiyulao-cad`）的使用许可；
- 赞助、捐赠的接收与用途；
- 名单变更、渠道账号与仓库 Admin 权限的授予与回收。
