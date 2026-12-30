# `maiyulao-cad` 全渠道上架与分发状态清单

> 版本以 GitHub [Releases latest](https://github.com/daugf2527/maiyulao-cad/releases/latest) 与 `scripts/ci/sync_versions.py --check` 为准（当前工作区 `v13.5.0`；旧版 `v11.4.0` / `v12.4.0` 等网页缓存已过期）。其他渠道保留历史快照，未随本次同步重新验证。
> 配合发版操作指南使用：[release_and_marketplace_sync.md](./release_and_marketplace_sync.md)
> 各渠道实时跟版状态请运行 `python3 scripts/channel_version_watch.py --tag vX.Y.Z` 查询；本表只记录渠道机制与人工渠道快照。
> 推荐 Agent / 绘图入口：使用 JS 编译器 `maiyulao-cad eval --file <script.js>`（或默认 MCP `cad_eval`）；旧 JSON `annotate --create` 仍保留兼容但不再作为主入口。

---

## 一、包管理与二进制分发渠道

| 渠道 | 实测状态 | 线上版本 | 本地配置 / 入口 | 同步与缺口说明 |
|---|---|---|---|---|
| **GitHub Releases** | 以 [发布页](https://github.com/daugf2527/maiyulao-cad/releases/latest) 为准 | 以 [Releases latest](https://github.com/daugf2527/maiyulao-cad/releases/latest) 为准（当前工作区 `v13.5.0`） | `.github/workflows/release.yml` | 标签触发各平台 CLI、Python wheel 和源码包构建。构建通过后上传产物及 `SHA256SUMS.txt` |
| **PyPI** (`pip install maiyulao-cad`) | ✅ 已上架 | [当前版本](https://pypi.org/project/maiyulao-cad/) | `pyproject.toml`, `.github/workflows/release.yml` | 已绑定 PyPI OIDC Trusted Publisher（`pypi` environment） |
| **Homebrew** (自建 Formula) | ✅ 已配置 | — | `Formula/maiyulao-cad.rb` | 每次 GitHub Release 后需同步新 tag 与 `SHA256SUMS` |
| **一键安装脚本** | ✅ 已配置 | — | `install.sh`, `install.ps1` | 发版后需同步脚本内 `FALLBACK_VERSION` 与内置 `SHA256` |
| **Docker** | ✅ 已配置 | — | `Dockerfile` | 本地按需构建镜像（约 80 MB 无头运行镜像） |
| **npm** (`maiyulao-cad`) | ✅ 已上架（2026-12-30 实测） | [当前版本](https://www.npmjs.com/package/maiyulao-cad) | `package.json`, `npm/`, `.github/workflows/release.yml` | 由 `ENABLE_NPM_PUBLISH` 开关控制；跟版状态以 `scripts/channel_version_watch.py` 实测为准 |
| **crates.io** (`maiyulao-cad`) | ❌ 未上架 | — | `rust/cadpeek_rs/Cargo.toml`, `.github/workflows/release.yml` | Workflow 已就绪，需配置 `CARGO_REGISTRY_TOKEN` |

---

## 二、AI Agent / MCP 市场与客户端生态

| 渠道 | 状态与机制 | 线上版本 | 本地配置 / 入口 | 备注 |
|---|---|---|---|---|
| **Official MCP Registry** | ✅ 已上架 | [查询当前版本](https://registry.modelcontextprotocol.io/v0.1/servers/io.github.daugf2527%2Fmaiyulao-cad/versions/latest) | `server.json`, `.github/workflows/mcp-registry.yml` | ID: `io.github.daugf2527/maiyulao-cad`；通过 GitHub OIDC 运行 `mcp-registry.yml` 发布 |
| **PulseMCP / Glama** | 🔄 自动聚合 | 随 Registry | — | 定时从 Official MCP Registry 与 GitHub Topics 自动同步 |
| **GitHub Copilot / VS Code MCP Gallery** | 🔄 审核后自动同步 | 随 Registry | — | 经 `partnerships@github.com` 收录后自动跟进 Official MCP Registry |
| **Claude Code 插件市场** | ✅ 自建市场已配 | — | `.claude-plugin/plugin.json`, `.claude-plugin/marketplace.json` | 需递增 `plugin.json` 版本号后由用户 `claude plugin update` 拉取 |
| **OpenAI Codex 插件市场** | ✅ 自建市场已配 | — | `.codex-plugin/plugin.json`, `.agents/plugins/marketplace.json` | 通过 `codex plugin marketplace upgrade` 拉取 `main` 最新配置 |
| **Google Gemini CLI Extensions** | ✅ 已配置 | — | `gemini-extension.json`, `skills/maiyulao-cad/SKILL.md` | 官方每日按 `gemini-cli-extension` Topic 自动抓取 |
| **Cursor Marketplace** | 📝 人工审核提报 | — | `.cursor-plugin/plugin.json` | 大版本通过 `https://cursor.com/marketplace/publish` 提交复核 |
| **Cline MCP Marketplace** | ✅ 已提报 / 自动读仓 | — | `README.md`, `llms-install.md` | Issue `#4688`；安装时直接读取仓库最新文档 |
| **Trae / Trae CN** | ✅ 一键导入链接 | — | `.trae/mcp.json`, `README.md`, `README_ZH.md` | 内置 `trae://` 与 `trae-cn://` 协议导入链接 |

---

## 三、国内生态 & Skill 市场

| 渠道 | 状态与机制 | 本地配置 / 入口 | 备注 |
|---|---|---|---|
| **魔搭 ModelScope MCP 广场** | ✅ 已上架（人工后台维护） | — | 后台：`https://www.modelscope.cn/mcp/servers/wodhfs/maiyulao-cad/setting` |
| **腾讯 SkillHub** (WorkBuddy / DSH) | ✅ 已上架（手动 / CLI 推送） | `skills/maiyulao-cad/SKILL.md` | 后台：`https://skillhub.cn/dashboard`，打包上传或 `skillhub push && skillhub publish` |
| **Vercel `skills.sh`** | ✅ 实时拉取 | `skills/maiyulao-cad/SKILL.md` | 用户运行 `npx skills add daugf2527/maiyulao-cad` 实时获取 |
| **DSH 聚合源** (`dsh-skill-mcp-market`) | ✅ 已间接打通 | — | 通过聚合 Official MCP Registry / 魔搭 / SkillHub / `skills.sh` 自动可见 |
| **DSH 原生插件目录** (`dsh-plugin.org`) | ⏳ 暂未上架 | — | 需先打通 npm，并构建含 `cordis.patch.yml` 与 `apply(ctx)` 的包装包（如 `dsh-maiyulao-cad`） |

---

## 四、当前版本与历史说明

- 当前工作区版本号由 `scripts/ci/sync_versions.py --check` 统一校验（`13.5.0`）；最新线上资产与 `SHA256SUMS.txt` 请始终以 [Releases latest](https://github.com/daugf2527/maiyulao-cad/releases/latest) 为准，发版后按 [release_and_marketplace_sync.md](./release_and_marketplace_sync.md) 同步 Tier-B 安装脚本校验值与 `server.json` MCPB 哈希。
- 主仓为 `daugf2527/maiyulao-cad`（v12.0.0 起协议为 `AGPL-3.0-only`）；切勿以第三方分叉或过期搜索缓存作为版本号依据。
- 无头 CLI 二进制并非桌面 GUI；如经镜像下载 release 包（如 `gh-proxy.com`），请务必使用官方 `SHA256SUMS.txt` 校验完整性。
