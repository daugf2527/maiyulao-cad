<p align="center"><img src="./assets/logo-400.png" width="160" alt="Maiyulao CAD 卖鱼佬看图王"></p>

# 🐟 Maiyulao CAD（卖鱼佬看图王）

### 免装 AutoCAD，让任何 AI 直接打开、读懂、修改和测量 DWG/DXF 图纸

**免费开源 · 任何 AI 工具都能接 · Windows、Mac、Linux、安卓手机都能跑 · 图纸不上传**

[English](./README.md) | **简体中文** · [下载](https://github.com/daugf2527/maiyulao-cad/releases/latest) · [更新日志](./CHANGELOG.md)

> **💎 本项目由 [AIPayPro](https://aipaypro.net/?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad) 赞助** · ChatGPT Plus / Pro 免密码原号直充，支付宝 / 微信 / USDT 秒发，30 天质保。
> <a href="https://aipaypro.net/?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad"><picture><source media="(prefers-color-scheme: dark)" srcset="https://aipaypro.net/brand/aipaypro-logo-v2-on-dark.png"><img src="https://aipaypro.net/brand/aipaypro-logo-v2.png" height="28" alt="AIPayPro"></picture></a>
> 👉 [立即开通 / 查价](https://aipaypro.net/?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad) · [已有 Plus 补差升 Pro](https://aipaypro.net/upgrade?utm_source=github&utm_medium=readme_zh&utm_campaign=maiyulao-cad)

电脑没装 AutoCAD，DWG 图纸打不开？要数门窗阀门、量管线面积、查假尺寸、批量 DWG 转 PDF？把图纸交给你的 AI，它直接读几何、图块、图层和文字，拿到真数字，不用对着截图猜。

就一个约 21MB 的小文件。免 AutoCAD、免 ODA、免授权费，MIT 商用免费。全本地离线运行，图纸不出你的机器。

![Maiyulao CAD 实测渲染：真实 DWG 图纸直接打开、算量、审图](./docs/showcase_public_zh.jpg)

## 先看实录

![一句话让 AI 拆摩托车发动机工程图，本地运行实录](./docs/m125-deepseek.gif)

- **一句话画出 180㎡ 三室一厅户型图**，画完直接算量：[知乎视频](https://www.zhihu.com/pin/2116471745997809290)
- **一句话把摩托车发动机拆成 6 张工程图纸**：[小红书视频](https://www.xiaohongshu.com/explore/6b21f6cc000000000f03074a)

两个都是本地运行、国产模型 DeepSeek 驱动。

| 自动算量：图块数量、管线长度、房间净面积 | 抓假尺寸：标 1500 实际画 1200，当场圈出 | 版本对比：改了什么出红线图 |
| --- | --- | --- |
| ![自动算量实测](./docs/screenshots/takeoff_area_showcase_zh.jpg) | ![假尺寸检查实测](./docs/screenshots/audit_tamper_showcase_zh.jpg) | ![版本对比红线实测](./docs/screenshots/diff_redline_showcase_zh.jpg) |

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

想自己敲命令行的，一条就够：`maiyulao-cad --help`。也有 Python（`pip install maiyulao-cad`）、Node.js 和 Docker。

## 精度与限制

工程量用于施工或采购前，先确认图纸单位和比例尺，结果带降级提示时先看提示。523 份历史 DXF 验证中，364 份有稳定面积参照，其中 18 份面积对比超出容差——关键工程量仍建议独立复核。超密图纸完整面积求解可能要几十秒。

## 免费与企业支持

MIT 协议，个人和商用都免费，可私有化部署，核心引擎一直免费。需要内网部署协助、图纸兼容适配、定制审图算量规则、优先修复或培训的团队，可付费购买支持，通过 GitHub Issues 联系报价。

## 社区

- **QQ 交流群：450053762**
- 报 bug、提需求：[GitHub Issues](https://github.com/daugf2527/maiyulao-cad/issues)

帮你省了装几个 G 的 CAD，或让你的 AI 第一次真正读懂 DWG 图纸的话，点个 Star 帮更多工程师找到它。

## 关键词

Maiyulao CAD · 卖鱼佬看图王 · maiyulao-cad · AI读DWG图纸 · DWG查看器 · DWG编辑器 · 免装CAD看图 · AutoCAD替代 · DWG算量 · 图纸算量 · 工程量统计 · 图块统计 · 管线长度统计 · AI审图 · 假尺寸检查 · 图纸版本对比 · DWG转PDF · CAD MCP · DWG MCP · AI Agent CAD工具 · 企业私有化部署 · 内网部署 · 商业支持 · 定制开发

## 致谢

特别感谢项目协作者 [@tqsJohn](https://github.com/tqsJohn) 对 `maiyulao-cad` 的重要贡献与持续支持！

同时感谢 [LINUX DO](https://linux.do) 社区的反馈与支持。

## 许可证

[MIT](./LICENSE)，可免费商用和私有部署。
