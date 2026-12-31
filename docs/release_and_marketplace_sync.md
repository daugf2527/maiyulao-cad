# `maiyulao-cad` 多渠道发布与版本同步指南

本文档记录 **卖鱼佬看图王 (`maiyulao-cad`)** 在发布新版本（如 `v13.5.0` / `v14.0.0`）时，如何将代码、二进制包、插件清单、卖点文案与社区信息同步至海内外各大 AI Agent 官方插件市场。

---

## 一、发版前必改版本号清单（本地仓库）

先运行 `python3 scripts/ci/sync_versions.py --bump X.Y.Z`（或 `--bump major|minor|patch` 由当前版本自动推算）更新源码和插件清单，再同步工作区锁文件、`rust/cadpeek_rs/pyproject.toml`、技能说明与 Docker 示例。检查中英文 README、`CHANGELOG.md` 和分发状态。发布工作流按 `## [X.Y.Z]` 提取该版本的更新记录。

### 版本号判定（`--bump` 机器强制，依据 [SemVer 2.0.0](https://semver.org/lang/zh-CN/)）

| 变更类型 | 递增位 | 示例（自 `13.5.0`） |
|---|---|---|
| 不兼容变更：`cad_eval` / CLI 动词 / MCP 工具 / 输出字段不兼容、许可证变更 | major（minor、patch 归零） | `--bump major` → `14.0.0` |
| 向后兼容的新功能、新实体支持、新平台 | minor（patch 归零） | `--bump minor` → `13.6.0` |
| 仅向后兼容的缺陷修复 | patch | `--bump patch` → `13.5.1` |
| 预发布 | 任意位加 `-rc.N` | `14.0.0-rc.1` → `14.0.0` |

`--bump` 会拒绝非递增版本（降级、同版本、`13.5.0 → 13.5.0-rc.1`）以及未归零的进位（`13.5.0 → 14.1.0` / `13.6.1`），文件保持不变并以退出码 2 失败；仅在修复误操作时使用 `--force` 跳过该检查。

1. **核心工程与包清单**
   - `rust/cadpeek_rs/Cargo.toml`
   - `pyproject.toml`
   - `package.json`（保留 `"mcpName": "io.github.daugf2527/maiyulao-cad"`）
2. **各 Agent 官方插件清单**
   - `.claude-plugin/plugin.json` & `.claude-plugin/marketplace.json`（改完运行 `claude plugin validate .` 校验）
   - `.cursor-plugin/plugin.json`
   - `.codex-plugin/plugin.json`
   - `gemini-extension.json`
   - `skills/maiyulao-cad/SKILL.md`
   - `server.json`（注意 `description` 必须 `<= 100` 字符；发完 GitHub Release 后更新 `.mcpb` 的 `identifier` 与 `fileSha256`）
3. **安装脚本与 Homebrew（待 GitHub Release 生成 `SHA256SUMS.txt` 后同步）**
   - `Formula/maiyulao-cad.rb`
   - `install.sh`（`FALLBACK_VERSION` + `lookup_builtin_sha256`）
   - `install.ps1`（`$FallbackVersion` + `$BuiltinSha256`）
   - `npm/scripts/postinstall.js`（`BUILTIN_SHA256`）

发布资产齐全后，核对 `SHA256SUMS.txt`，确认包含 Linux x86_64 MCPB、各平台 CLI、wheel 与源码包的校验值，再运行 `python3 scripts/ci/sync_versions.py --sync-release-sha256 SHA256SUMS.txt --version X.Y.Z`。用 `--check --require-tag-match` 核对安装器与源码版本。

各渠道是否跟上本次 tag，用 `python3 scripts/channel_version_watch.py --tag vX.Y.Z`（省略 `--tag` 则对比 GitHub Releases latest；加 `--json` 输出机器可读报告）实时探测 npm、PyPI、crates.io、Scoop、winget、Homebrew tap、Official MCP Registry、LobeHub、mcprush。版本按 SemVer 2.0.0 优先级比较（`13.6.0-rc.1` 视为落后于 `13.6.0`）；退出码 0 = 全部对齐，1 = 有渠道过期或未上架，2 = 仅探针失败（含 GitHub 不可达），探针失败绝不当作已同步。CI 中设置 `GITHUB_TOKEN` 可避免 GitHub API 匿名限流。

---

## 二、各渠道更新同步方式总表

### 1. 自动同步渠道（GitHub Push / Release 后无需额外操作）

| 渠道 | 同步触发机制 | 备注 |
|---|---|---|
| **Claude Code 自建市场** | 用户执行 `claude plugin update` 时拉取 `main` 最新 `.claude-plugin/` | 必须递增 `plugin.json` 的 `version`，否则客户端提示已是最新 |
| **OpenAI Codex 自建市场** | `codex plugin marketplace upgrade` 拉取 `main` 最新 `.codex-plugin/` | 同步更新 `.agents/plugins/marketplace.json` |
| **Google Gemini CLI Extensions** | 官方每日爬虫抓取带 `gemini-cli-extension` Topic 的最新 Release / `main` | 自动读取根目录 `gemini-extension.json` 与 `SKILL.md` |
| **Vercel `skills.sh`** | 用户运行 `npx skills add daugf2527/maiyulao-cad` 实时拉取最新 `SKILL.md` | 无需手动提交 |
| **PulseMCP / Glama** | 自动从 **Official MCP Registry** 与 GitHub Topics 定时同步 | 见下方 Official MCP Registry 同步步骤 |

### 2. 半自动渠道（跑 1 条脚本 / GitHub Action 即可）

1. **PyPI（`pip install maiyulao-cad`）**
   - **机制**：已绑定 PyPI OIDC Trusted Publisher（`release.yml` / environment `pypi`）。
   - 推送 `vX.Y.Z` 标签会触发 GitHub 构建和发布。PyPI、npm 和 crates.io 分别读取 `ENABLE_PYPI_PUBLISH`、`ENABLE_NPM_PUBLISH` 和 `ENABLE_CRATES_PUBLISH`。已启用 PyPI 的标签发布。手动派发需要填写已有标签。若 GitHub Release 已有校验清单和 Python 包，可执行 `gh workflow run release.yml --ref main -f tag=vX.Y.Z -f python_only=true` 单独补发 PyPI。若缺 Apple Silicon wheel，会在 Intel Mac 上交叉编译并检查架构，再追加该文件和校验值。
   - **发布前 CI 门禁**：自动发版和手动补发默认都要求该标签指向的确切提交在 `main` 的 push CI 中最近一次结果为成功。没有记录、仍在运行、取消或失败都会阻止发布；请按运行日志中的 SHA 检查或重跑对应的 CI，再重试发布。
   - **历史版本例外**：仅在确需补发时，从 `main` 手动派发同一工作流，显式设置 `skip_ci_gate=true` 和非空的 `ci_gate_skip_reason`。操作人、目标 SHA、理由和运行链接会公开记录在日志及 Actions 摘要中；请勿在理由中填写密钥。此选项不跳过标签和产物的校验。
2. **Official MCP Registry（`registry.modelcontextprotocol.io`）**
   - **机制**：版本不可变（immutable），每次发版需更新 `server.json` 中的 `version`、`.mcpb` 下载 URL 与 `fileSha256`。
   - **同步方式**：
     1. 核对 Release 工作流生成的 `maiyulao-cad-X.Y.Z.mcpb` 与 `SHA256SUMS.txt`；
     2. 更新 `server.json` 并推送到 `main`；
     3. 运行 `gh workflow run mcp-registry.yml`（通过 GitHub OIDC 免密发布到 Official MCP Registry）。
3. **GitHub Copilot / VS Code MCP Gallery**
   - **机制**：首次通过 `partnerships@github.com` 人工审核收录后，后续新版本会**自动从 Official MCP Registry 同步**，无需重复发邮件。

### 3. 人工后台更新渠道（仅在功能/卖点/大版本变更时操作）

| 渠道 | 后台地址 | 同步方式 |
|---|---|---|
| **魔搭 ModelScope MCP 广场** | `https://www.modelscope.cn/mcp/servers/wodhfs/maiyulao-cad/setting` | 仅在介绍文案、标签、配置方式变化时点编辑更新 |
| **腾讯 SkillHub（WorkBuddy / DSH）** | `https://skillhub.cn/dashboard` | 将最新 `skills/maiyulao-cad/` 打包为 `.zip` 在控制台上传新版本，或使用 `skillhub push && skillhub publish` |
| **Cursor Marketplace** | `https://cursor.com/marketplace/publish` | Cursor 官方对每次版本更新实行人工复核，重大版本可按邮件通知或门户引导提交更新 |
| **Cline MCP Marketplace** | `https://github.com/cline/mcp-marketplace/issues/4688` | Cline 安装时直接读取仓库最新 `README.md` / `llms-install.md`，通常无需重新提 Issue |

---

## 三、DSH 原生插件目录（`dshmk.com` / `dshbazaar.io` / `dsh-plugin.org`）上架说明

DeepSeek Harness（DSH）生态包含两条完全不同的路径：

1. **Skill + MCP 聚合源（当前已打通）**
   - DSH 桌面端的 `dsh-skill-mcp-market` 等主流市场插件直接聚合了 **Official MCP Registry**、**魔搭 ModelScope**、**腾讯 SkillHub** 与 **`skills.sh`**。
   - 用户无需原生 DSH 插件，即可在 DSH 的「SKILL 技能 & MCP 连接器」面板搜索并安装 `maiyulao-cad`。

2. **DSH 原生插件目录（`dshmk.com` / `dshbazaar.io` / `dsh-plugin.org`）**
   - **能否上架**：**可以**，但当前纯 Rust CLI + `mcp.json` 仓库形态**不能直接被 DSH 原生插件加载器识别**（不能只打 `dsh-plugin` Topic 空挂）。
   - **硬性前提条件**：
     1. 必须包含 DSH（Cordis）插件骨架：
        - `package.json`：声明 `"type": "module"`、`"main": "index.js"`、`"files": ["index.js", "cordis.patch.yml"]` 以及必需字段 `"dsh": { "bundle": { "patch": "./cordis.patch.yml" } }`；
        - `cordis.patch.yml`：声明将插件挂载进 DSH profile 配置树；
        - `index.js`：具名导出 `name` 与 `apply(ctx)` 函数（通过 `ctx.tools` 或 MCP 客户端将 `maiyulao-cad mcp` 注册为工具，且不能是纯空壳清单）。
     2. 公开仓库需添加 GitHub Topic `dsh-plugin`，README 需写明 `dsh plugin --profile web add <package>` 安装命令。
     3. 建议发布到公共 **npm** 源（主推分发方式），然后在 `dsh plugin --profile demo add` 实机验证状态为 `ACTIVE` 后提交到 `dsh-plugin.org`。
   - **推荐做法**：待 npm 账号注册打通后，可新建一个轻量包装包（如 `dsh-maiyulao-cad`），通过 `apply(ctx)` 自动拉起并注册 `maiyulao-cad mcp`，即可正式进入 DSH 原生插件目录。

## 渠道全开清单（主人号一次性设置，2026-12-31）

发版工作流各渠道 job 都已写好，靠仓库变量+密钥开关。主人号在
Settings → Secrets and variables → Actions 里设：

| 变量 | 值 | 配套密钥 |
|---|---|---|
| ENABLE_PYPI_PUBLISH | true | 无（OIDC Trusted Publishing） |
| ENABLE_NPM_PUBLISH | true | NPM_TOKEN（npm 账号 maiyulaocad 的 publish token） |
| ENABLE_SYNC_BACK | true | 无（GITHUB_TOKEN 写 main） |
| ENABLE_MCP_REGISTRY_PUBLISH | true | 无（GitHub OIDC） |
| ENABLE_HOMEBREW_TAP_SYNC | true | HOMEBREW_TAP_TOKEN（只授权 daugf2527/homebrew-tap、仅 Contents 读写的 fine-grained PAT；Formula 由发版提交 + 本 tag 的 SHA256SUMS.txt 生成，`skip_macos` 发版与预发布 tag（如 `v14.1.0-rc.1`）不同步，tap 已是更新版本时不回退） |
| ENABLE_WINGET_RELEASE | 首个 winget-pkgs PR 合并后再开 | WINGET_TOKEN（public_repo PAT） |
| ENABLE_CRATES_PUBLISH | 暂不开 | acadrust git 依赖未发布到 crates.io，开了必失败 |

设完跑 `python3 scripts/channel_version_watch.py` 验证各渠道版本对齐。
LobeHub 不在发版流水线内：合并 lhm.plugin.json 后主人号用
@lobehub/market-cli claim + publish 一次，之后每版 publish 跟版。
