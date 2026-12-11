# `maiyulao-cad` 多渠道发布与版本同步指南

本文档记录 **卖鱼佬看图王 (`maiyulao-cad`)** 在发布新版本（如 `v11.0.1` / `v12.0.0`）时，如何将代码、二进制包、插件清单、卖点文案与社区信息同步至海内外各大 AI Agent 官方插件市场。

---

## 一、发版前必改版本号清单（本地仓库）

每次准备发布新版本 `vX.Y.Z` 时，先同步以下文件中的 `version` 字段：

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
   - **同步方式**：打 tag `git tag vX.Y.Z && git push origin vX.Y.Z` 自动触发 `release.yml`，或在 GitHub 执行 `gh workflow run release.yml -f tag=vX.Y.Z`。
2. **Official MCP Registry（`registry.modelcontextprotocol.io`）**
   - **机制**：版本不可变（immutable），每次发版需更新 `server.json` 中的 `version`、`.mcpb` 下载 URL 与 `fileSha256`。
   - **同步方式**：
     1. 将新版本 `maiyulao-cad-X.Y.Z.mcpb` 上传至对应 GitHub Release；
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
