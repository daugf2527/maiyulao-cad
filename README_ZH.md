<p align="center"><img src="./web/src/assets/brand/logo.svg" width="160" alt="Maiyulao CAD 卖鱼佬看图王"></p>

# 🐟 Maiyulao CAD（卖鱼佬看图王）

### 不装 AutoCAD 和天正，让 AI 直接看、画、算 DWG 图纸，DeepSeek 也能画 CAD 图

**免费开源 · 任何 AI 工具都能接 · Windows、Mac、Linux、安卓手机都能跑 · 图纸不上传**

<p>
  <a href="https://github.com/daugf2527/maiyulao-cad/actions/workflows/ci.yml"><img src="https://github.com/daugf2527/maiyulao-cad/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/daugf2527/maiyulao-cad/releases/latest"><img src="https://img.shields.io/github/v/release/daugf2527/maiyulao-cad?label=release" alt="最新版本"></a>
  <a href="https://pypi.org/project/maiyulao-cad/"><img src="https://img.shields.io/pypi/v/maiyulao-cad?label=PyPI" alt="PyPI"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg" alt="协议: AGPL-3.0-only"></a>
  <a href="https://github.com/daugf2527/maiyulao-cad/stargazers"><img src="https://img.shields.io/github/stars/daugf2527/maiyulao-cad?style=flat" alt="GitHub Stars"></a>
</p>

[English](./README.md) | **简体中文** · [下载](https://github.com/daugf2527/maiyulao-cad/releases/latest) · [文档索引](./docs/README.md) · [更新日志](./CHANGELOG.md) · [贡献指南](./CONTRIBUTING.md) · [安全策略](./SECURITY.md) · [行为准则](./CODE_OF_CONDUCT.md)

> **💎 本项目由 [AIPayPro](https://aipaypro.net/go/maiyulao-cad?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad) 赞助** · ChatGPT Plus / Pro 免密码原号直充，支付宝 / 微信 / USDT 秒发，30 天质保。
> <a href="https://aipaypro.net/go/maiyulao-cad?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad"><picture><source media="(prefers-color-scheme: dark)" srcset="https://aipaypro.net/brand/aipaypro-logo-v2-on-dark.png"><img src="https://aipaypro.net/brand/aipaypro-logo-v2.png" height="28" alt="AIPayPro"></picture></a>
> 👉 [立即开通 / 查价](https://aipaypro.net/go/maiyulao-cad?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad) · [已有 Plus 补差升 Pro](https://aipaypro.net/upgrade?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad)

> **🚀 本项目由 [团团AI](https://tuantuan-ai.app/home) 赞助** · 致力于提供开放、稳定、高性价比的 AI API 接入服务。平台支持 Claude、OpenAI、Gemini、Deepseek 等热门模型的 API 中转服务，价格低至官方原价的 7%。
>
> 👉 [立即接入 / 了解更多](https://tuantuan-ai.app/home)

电脑没装 AutoCAD，DWG 图纸打不开？天正图纸打开全是代理对象、门窗墙柱不显示？Mac 上看不了 DWG？要数门窗阀门、量管线面积、查假尺寸、几百张 DWG 批量转 PDF，或者让 AI 从零画一张户型图、压力管道焊点图？把图纸交给你的 AI，它直接读几何、图块、图层和文字，拿到真数字，不用对着截图猜；画图也是真生成能打开的 DWG/DXF，不是生成一张图片。

就一个约 21MB 的小文件。免 AutoCAD、免 ODA、免授权费，采用 `AGPL-3.0-only` 开源协议。全本地离线运行，图纸不出你的机器。

![Maiyulao CAD 实测渲染：真实 DWG 图纸直接打开、算量、审图](./docs/showcase_public_zh.jpg)

## 先看实录

https://github.com/user-attachments/assets/04b0af93-0294-40e9-92b3-a1fdfdd9d2da

**WebUI 实录 55 秒**：不装 AutoCAD，网页里直接看 DWG 图纸，右边自动算量。这里播放不了（PyPI、npm、crates.io 或离线安装包）？[点这里直接看视频](https://github.com/user-attachments/assets/04b0af93-0294-40e9-92b3-a1fdfdd9d2da)。

- **一句话画出 180㎡ 三室一厅户型图**，画完直接算量：[知乎视频](https://www.zhihu.com/pin/2116471745997809290)
- **一句话把摩托车发动机拆成 6 张工程图纸**：[小红书视频](https://www.xiaohongshu.com/explore/6b21f6cc000000000f03074a)

两个都是本地运行、国产模型 DeepSeek 驱动。

| 自动算量：图块数量、管线长度、房间净面积 | 抓假尺寸：标 1500 实际画 1200，当场圈出 | 版本对比：改了什么出红线图 |
| --- | --- | --- |
| ![自动算量实测](./docs/screenshots/takeoff_area_showcase_zh.jpg) | ![假尺寸检查实测](./docs/screenshots/audit_tamper_showcase_zh.jpg) | ![版本对比红线实测](./docs/screenshots/diff_redline_showcase_zh.jpg) |

## 你是不是遇到这些事

- **天正图纸打不开、不装天正看图**：天正图纸打开全是代理对象、门窗墙柱不显示？不装天正也能看：墙、门、窗、柱、尺寸这 5 大构件能解出来，能数、能量、能算量；说实话，复杂的天正对象不全，解不出的会明确告诉你，不会装作看懂了。
- **DWG批量转PDF**：几百张 DWG 一张张打开转 PDF 太费劲？DWG批量转PDF，一次转成可搜索的矢量 PDF，还能按图框拆分、列图号图名。
- **焊点图怎么画**：压力管道焊点图要一个个标焊口？把单线图、管线图连同焊口清单交给 AI，AI画CAD图按你给的位置画出焊口符号、引线和编号，存成 DWG/DXF。说实话，目前没有焊口识别：不会自己找焊口、自动编号或统计数量；图里的焊口如果本来就是图块，可以像其他图块一样统计。
- **DeepSeek画CAD**：DeepSeek 能画 CAD 图吗？能。DeepSeek画CAD、AI画CAD图，一句话生成户型图，生成的是能打开的 DWG/DXF，不是图片；text to CAD，本地运行，图纸不上云。
- **Mac看DWG图纸**：Mac 上看不了 DWG、还要装虚拟机？Mac看DWG图纸不用折腾：Mac、Win、Linux、Android 都能跑，不装 AutoCAD 直接看、量、算，自动算量、AI审图、查假尺寸一起做。

## 安装：丢给 AI 一句话

复制这句，粘贴到任何 AI 工具里——Claude Code、Cursor、Codex、Windsurf、Cline、Trae、Cherry Studio、DeepSeek，你用哪个都行。它自己下载、配置、测试，装好教你用：

```text
https://github.com/daugf2527/maiyulao-cad 帮我下载好，配置到当前 AI 工具内当成 MCP 工具或者 CLI 命令工具；配置完成后，你自己找一份（或生成一份）CAD 图纸文件自己测试一遍，后续要教我怎么使用。
```

想自己装的：Windows 用 PowerShell 跑 `irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex`；Linux、Mac、安卓 Termux 跑 `curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh`。也可以去 [Releases](https://github.com/daugf2527/maiyulao-cad/releases/latest) 下载对应系统的包。手动接 MCP 就一条配置：命令 `maiyulao-cad`，参数 `mcp`。

## 怎么用

直接用大白话告诉 AI 想干什么，它自己选命令。比如：

- “数出这张图所有门窗型号，按图层汇总墙长，算房间净面积，导出 CSV。”
- “查这张图有没有假尺寸，圈出来写到副本里。”
- “对比两版图纸改了什么，生成红线 PDF。”
- “这张图里有 25 个图框，逐个拆成可搜索 PDF，列出图号图名。”

能干的活：免装 CAD 看图读图、自动算量（图块数量、管线长度、净面积，导出 CSV/JSON）、抓假尺寸、版本对比出红线、DWG 转可搜索矢量 PDF/SVG/JPG、AI 画图改图（永远写新文件，不覆盖原图）。支持国标、ISO、DIN、JIS、KS 标题栏，`.shx` 钢筋字体和天正实体。

### 四大核心 API 模块

四个入口——**CLI**（`maiyulao-cad`）、**MCP**（单工具 `cad_eval`）、**内嵌 JS/TS**（`cad.*`，共 37 个导出，调 `cad.help()` 查 ≤2 KiB 四大模块目录，`cad.dts()` 查完整声明）和 **Python**（`cadpeek` 薄 PyO3 封装）——共用同一套纯 Rust 内核，按四大模块对齐：

| 模块 | 核心能力 | CLI | JS/TS（`cad_eval`） |
| --- | --- | --- | --- |
| **1. 看图与查询渲染** | 图纸结构/图签/表格提取、空间 R 树查询、JPG/PNG/SVG 渲染、本地浏览器 WebUI | `inspect`、`query`、`render`、`web` | `cad.open()`、`cad.inspect()`、`cad.query()`、`cad.render()` |
| **2. 画图改图与参数化** | 非破坏性新建/事务改图、历史回溯、对象捕捉、2D 约束求解、参数化依赖图 | `annotate`、`eval` | `cad.Drawing`、`cad.EditTransaction`、`cad.EditHistory`、`cad.snap`、`new cad.Sketch()`、`new cad.ConstructionIR()`、`new cad.Path()`、`cad.create()`、`cad.edit()`、`cad.annotate()` |
| **3. PDF ↔ DWG 双向转换** | 矢量 PDF 转 DWG/DXF（默认 `mode='recover'`、`useSourceIdentity=true`；扫描/混合页交 VLM）；DWG 导可搜索分层 PDF 与图框拆分 | `import-pdf`、`render -o *.pdf`（`--split-frames`） | `cad.importPdf()`、`cad.render()` |
| **4. 算量、审图与对比** | 图块计数、线长/净面积、活公式 `.xlsx`、假尺寸与国标审计、三层版本红线对比 | `measure`、`audit`、`diff` | `cad.measure()`、`cad.audit()`、`cad.diff()`、`cad.exportXlsx()`、`cad.booleanPolygons()`、`cad.offsetPolygon()`、`cad.layoutLabels()`、`cad.place()`、`cad.match()` |

想自己敲命令行的，跑 `maiyulao-cad --help`（另有 `doctor`、`mcp`、`eval`、`web`）。也有 Python（`pip install maiyulao-cad`）、Node.js 和 Docker。

## 精度与限制

工程量用于施工或采购前，先确认图纸单位和比例尺，结果带降级提示时先看提示。523 份历史 DXF 验证中，364 份有稳定面积参照，其中 18 份面积对比超出容差——关键工程量仍建议独立复核。超密图纸完整面积求解可能要几十秒。

## 免费与企业支持

自 `v12.0.0` 起，本项目采用 **`AGPL-3.0-only`**（GNU Affero General Public License v3.0）开源协议；历史版本 `<= v11.7.0` 仍保持 MIT 协议。遵守 `AGPL-3.0-only` 条款即可免费开源使用与二次开发。如需闭源商业集成、私有化商业授权、内网部署协助、图纸兼容适配、定制审图算量规则、优先修复或培训，请通过 [GitHub Issues](https://github.com/daugf2527/maiyulao-cad/issues) 联系。

## 社区

- **QQ 交流群：450053762**
- 报 bug、提需求：[GitHub Issues](https://github.com/daugf2527/maiyulao-cad/issues)

帮你省了装几个 G 的 CAD，或让你的 AI 第一次真正读懂 DWG 图纸的话，点个 Star 帮更多工程师找到它。

<details>
<summary>搜索关键词</summary>

AI画CAD图 · DeepSeek画CAD · 一句话生成户型图 · 不装天正看图 · 天正图纸打不开 · 天正代理对象 · 焊点图怎么画 · 压力管道焊点图 · DWG批量转PDF · Mac看DWG图纸 · 不装AutoCAD看DWG · DWG打不开 · 自动算量 · AI审图 · 查假尺寸 · 数门窗 · 图块统计 · 管线长度统计 · 房间面积测量 · 工程量清单 · 图纸对比 · 红线对比 · 图框拆分 · text to CAD · DWG MCP · CAD MCP · quantity takeoff · fake dimension audit · AI读DWG图纸 · DWG查看器 · 免装CAD看图 · 手机看DWG · AutoCAD替代 · 本地运行 · 图纸不上传 · Maiyulao CAD · 卖鱼佬看图王 · maiyulao-cad · QQ群450053762

</details>

## 谁在使用

- <a href="https://tzrender.com/"><img src="assets/tzrender.png" width="24" height="24" alt="TZrender" align="absmiddle" /></a> **[TZrender](https://tzrender.com/)**

## 致谢

感谢每一位支持 `maiyulao-cad` 的工程师与开发者——项目已突破 **1,000+ GitHub Stars**！

- 感谢核心上游纯 Rust DWG/DXF 编解码库 **[acadrust](https://github.com/hakanaktt/acadrust)**（[@hakanaktt](https://github.com/hakanaktt) & [@HakanSeven12](https://github.com/HakanSeven12)）以及优秀的开源 Rust 桌面/网页 2D/3D GPU CAD 软件 **[Open CAD Studio](https://github.com/HakanSeven12/OpenCADStudio)**（[@HakanSeven12](https://github.com/HakanSeven12)）在底层格式生态上的深度协作与支持！
- **社区贡献者**：衷心感谢 [@tqsJohn](https://github.com/tqsJohn)、[@yx-elite](https://github.com/yx-elite)、[@wcnzd](https://github.com/wcnzd)、[@suwubee](https://github.com/suwubee)、[@shanliuling](https://github.com/shanliuling)、[@Kaleidoscope-XinFang](https://github.com/Kaleidoscope-XinFang)、[@asldja101](https://github.com/asldja101)、[@AXBIAO](https://github.com/AXBIAO)、[@dhb520cat](https://github.com/dhb520cat)、[@xieqing0918](https://github.com/xieqing0918)、[@liujiaqi222](https://github.com/liujiaqi222)、[@Levier007](https://github.com/Levier007)、[@mj8724](https://github.com/mj8724)、[@pipiguai87-alt](https://github.com/pipiguai87-alt)、[@kanalia7355](https://github.com/kanalia7355) 的代码贡献，以及所有在群内和 Issue 中提交缺陷复现与图纸样本的开发者！
- 同时感谢 [LINUX DO](https://linux.do) 社区与 QQ 交流群伙伴们的持续反馈与支持。

## 许可证

自 `v12.0.0` 起采用 [AGPL-3.0-only](./LICENSE)（GNU Affero General Public License v3.0）开源协议；历史版本 `<= v11.7.0` 仍保持 MIT 协议。如需闭源商业集成或私有化商业授权，请通过 [GitHub Issues](https://github.com/daugf2527/maiyulao-cad/issues) 联系。

## MCP Directories

<div align="center">

[![M8ven Score](https://m8ven.ai/badge/mcp/daugf2527/maiyulao-cad)](https://m8ven.ai/mcp/daugf2527/maiyulao-cad?s=readme)
[mcpservers.org](https://mcpservers.org/zh-CN/servers/daugf2527/maiyulao-cad)

</div>


