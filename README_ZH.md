<div align="center">

# 🐟 卖鱼佬看图王 (Maiyulao CAD)

### 用 AI 绘制、编辑和审查 DWG / DXF 图纸，自动统计工程量
**免装 AutoCAD · 免配 ODA · 一个纯 Rust 单文件 · 支持本地离线处理 · 原生内置 MCP**

[![Release](https://img.shields.io/github/v/release/daugf2527/maiyulao-cad?include_prereleases&color=2ea44f)](https://github.com/daugf2527/maiyulao-cad/releases)
[![Downloads](https://img.shields.io/github/downloads/daugf2527/maiyulao-cad/total?color=2ea44f)](https://github.com/daugf2527/maiyulao-cad/releases)
[![Stars](https://img.shields.io/github/stars/daugf2527/maiyulao-cad?style=flat&color=eab308)](https://github.com/daugf2527/maiyulao-cad/stargazers)
[![Forks](https://img.shields.io/github/forks/daugf2527/maiyulao-cad?style=flat&color=0969da)](https://github.com/daugf2527/maiyulao-cad/network/members)
[![CI](https://img.shields.io/github/actions/workflow/status/daugf2527/maiyulao-cad/ci.yml?branch=main&label=CI)](https://github.com/daugf2527/maiyulao-cad/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/纯%20Rust%20单文件-零依赖-orange)](./rust/cadpeek_rs)
[![MCP Ready](https://img.shields.io/badge/原生%20MCP-Claude%20%7C%20Cursor%20%7C%20Codex%20%7C%20Windsurf-6f42c1)](#-ai-agent-与-mcp-一键接入)
[![Platforms](https://img.shields.io/badge/跨平台-Win%20%7C%20Mac%20%7C%20Linux%20%7C%20Android-0969da)](#-30-秒极速安装)

[English](./README.md) | **简体中文**

</div>

## v11.4.0 更新

**精确曲线包围面积拓扑、关联 HATCH 双向安全回写、尺度自适应几何公差与 24 位真彩色无损提取**，同时完整保留 `v11.3.1` 从零绘制可编辑图纸（`annotate --create`）与按需算量能力。下载并解压下方的命令行包，在解压目录运行这三条命令（未加入 PATH 时，Linux 和 macOS 请用 `./maiyulao-cad`，Windows PowerShell 请用 `.\maiyulao-cad.exe`）：

```sh
maiyulao-cad annotate --create examples/apartment.json -o apartment.dwg --json
maiyulao-cad render apartment.dwg -o plan.jpg --theme dark --max-px 1000
maiyulao-cad measure apartment.dwg --layer AREA --loops --json
```

将输出扩展名改为 `.dxf` 即可生成 DXF。也可用 MCP 的 `cad_annotate` 或 Python 的 `create_drawing`。修改现有图纸时，先查询快照，再将编辑结果写入新文件。

[户型图源文件](./examples/apartment.json) · [详图示例](./examples/detail-sheet.json) · [绘图与编辑指南](./examples/drawing.md)

![实绘住宅平面图，外轮廓 72 平方米](./examples/apartment.jpg)


- **按需算量**。只数图块用 `measure drawing.dwg --only blocks`，只算模型空间线长用 `measure drawing.dwg --layout Model --only lengths`。两者都会跳过闭环面积求解。
- **复用重复计算**。同一进程内，默认 Model 算量、闭环和审图可共享几何结果。多次启动 CLI 时，可设置 `CADPEEK_MEASURE_CACHE_DIR` 指向私有目录，默认关闭磁盘缓存。

[完整更新记录](./CHANGELOG.md#1140---2026-12-17) · [发布包与校验值](https://github.com/daugf2527/maiyulao-cad/releases/latest)

---

> ### 🤖 零门槛体验：不用自己看文档配环境，直接复制下面这句话发给你的 AI！
>
> 支持 **Claude Code / Cursor / Windsurf / Cline / Roo Code / Codex / Trae / Cherry Studio / Antigravity / OpenCode** 等任意 AI 工具：
>
> ```text
> https://github.com/daugf2527/maiyulao-cad 帮我下载好，配置到当前 AI 工具内当成 MCP 工具或者 CLI 命令工具；配置完成后，你自己找一份（或生成一份）CAD 图纸文件自己测试一遍，后续要教我怎么使用。
> ```

![卖鱼佬看图王 公开 DWG 渲染与解析实测展示](./docs/showcase_public_zh.jpg)
<p align="center"><sub><i>上图全部由 <code>maiyulao-cad</code> 纯 Rust 引擎基于公开开源测试数据集（<code>mlightcad</code> MIT · Autodesk 官方公开样图 · 美国华盛顿州交通部 WSDOT 公共领域标准图）实测直出。</i></sub></p>

---

## 💥 痛点直击：为什么你需要「卖鱼佬看图王」？

跟工程图纸打交道的团队，想用程序或 AI 大模型处理 `.dwg` / `.dxf`，几乎都会撞上这三堵墙：

- **正版 CAD / 商业 SDK 太贵太重**：AutoCAD 和商业开发包一年动辄 **$7,000+ 美金**，安装包几个 GB，服务器无头跑更是噩梦。
- **老派开源拼装包又慢又脆**：`ODA 转换器 + Qt + ezdxf + PyMuPDF` 一套下来近 **500 MB**，Linux 服务器没桌面就崩，新版 DWG 读出来一片空白，中文钢筋符号全变乱码，遇到 20 MB 以上的大总图直接卡死几分钟。
- **直接截图喂给大模型“肉眼看图”必翻车**：十几万图元缩成一张图，小字全糊了（实测纯视觉模型在密集施工图上**准确率不到 25%**）——房间面积靠瞎猜、嵌套图块全漏数，**更要命的是图纸被人“手改了假尺寸”，光看截图一辈子也查不出来！**

**卖鱼佬看图王（`maiyulao-cad`）把这件事彻底重做了一遍：**
一个纯 Rust 单文件直接读取 DWG 和 DXF，提取图块、表格、文字与尺寸。你可以核对几何来源、单位和近似提示，再交给 AI 整理工程清单。

---

## ⚡ 一张表看懂核心优势（全方位降维打击）

| 核心维度 | 商业 CAD / SDK<br/>(`AutoCAD / RealDWG`) | 传统开源拼装栈<br/>(`ODA + Qt + Python`) | 截图直喂多模态大模型<br/>(`GPT-4o / Claude / VL`) | 🐟 **卖鱼佬看图王**<br/>(`maiyulao-cad` 纯 Rust) |
| :--- | :---: | :---: | :---: | :---: |
| **授权费用** | 💰 $7,000+ / 年 | 免费（但 ODA 闭源受限） | 按高分辨率图片烧 Token | ✅ **100% MIT 免费开源（可商用）** |
| **体积与依赖** | 4 ~ 8 GB 桌面巨无霸 | ~487 MB（强绑 Qt / Xvfb / Python） | 无法直接打开 `.dwg` | ✅ **`<= 23 MiB` 单文件 CLI（仅依赖系统 `libc/libm`）** |
| **算量与面积精度** | 精确（需人工点选或二次开发） | 弧线/样条易失真，大图易崩 | ❌ **靠猜、漏数嵌套块、严重幻觉** | ✅ **可追溯曲线来源、近似与降级原因** |
| **抓「手改假尺寸」** | 需人工逐个点开属性查 | 无现成工具 | ❌ **完全看不出来** | ✅ **一秒揪出全部“图实不符”篡改标注** |
| **中文与复杂工程脏图** | 原生（缺天正插件仍丢墙门） | `.shx` 钢筋与老编码频繁乱码 | ❌ 密集管线与小字糊成一团 | ✅ **自带 `.shx` 笔画识钢筋、天正回退、五国标题栏** |
| **常规图纸与复杂闭环耗时** | 启动与打开笨重 | 动辄卡死超时（> 4 分钟） | 分辨率压缩后彻底不可读 | ✅ **常规查询/DXF 算量中位 `~0.21 秒`；上千闭环复杂图构面 `10~35 秒`** |
| **图纸保密与合规** | 本地（部分云组件外连） | 本地 | ❌ **涉密图纸上传公网极度危险** | ✅ **运行期 100% 纯离线 + 路径沙箱（仅 `npm` 首次安装需拉取或预置二进制）** |
| **跨平台与服务器部署** | 仅 Windows / Mac 桌面 | Linux 无界面极难部署 | 依赖云端 API | ✅ **Win / Mac / 无头 Linux / Docker / 安卓手机** |
| **AI Agent 接入体验** | 极难（COM 接口笨重） | 需自搭 Python 服务胶水 | 只能传截图瞎聊 | ✅ **原生内置 MCP Server + 7 大正交 AI 原语** |

---

## 🌟 八大杀手级核心能力与亮点

### 1️⃣ BOM 算量与闭环净面积
- **穿透式图块与管线统计**：自动展开任意层级的嵌套块（`INSERT`）、阵列块（`MINSERT`）与外部参照，按图层/图块统计设备数量与管线总长，一键导出 **Excel 双击直开的 UTF-8-SIG CSV 工程量清单**。
- **黑科技「以例找同」（`--like-bbox`）**：图纸被别人防拷“炸成了几百根散线”、根本没有图块怎么办？框选一个样例（比如一个消火栓或阀门），引擎基于几何拓扑特征**跨旋转、跨镜像、跨缩放**在全图自动把所有同类构件一个不落数出来！
- **曲线净面积与微缝修补**。量算圆弧、椭圆和样条，核对孔洞扣减与近似提示。`measure --loops --gap-tol` 按图纸单位设置间隙容差，使用前先确认比例和单位。
- **绝不胡编平方米**：严格区分**「经标注核验的物理面积（`total_net_area_m2`）」**与**「仅文件头声明的参考面积（`header_insunits_area_m2`）」**；同一张图里既有 `1:1` 平面又有 `10×` 放大节点详图时，自动拆分 `scale_zones` 独立计量，彻底杜绝算量翻车。

![BOM 算量、外部参照展开与局部高清裁图实测](./docs/screenshots/takeoff_area_showcase_zh.jpg)

### 2️⃣ 火眼金睛工程审图：一秒抓出「手改假尺寸」+ 建筑/机械专业审计包
- **专治“改数字不改图”**：设计师画了 `1200mm` 的疏散门，嫌改图麻烦直接把标注文字改成 `1500`？`audit` 自动比对每一个尺寸标注的**测量锚点真实几何距离 vs 显示文本数值**，所有篡改与比例异常无处遁形。
- **引线智能绑定**：基于 `R*-Tree` 空间索引自动计算引线箭头（`LEADER / MLEADER`）与目标几何图元的指向绑定关系。
- **内置行业深度套件**：
  - **建筑施工图模式（`--domain aec --with-axes`）**：自动提取建筑轴网编号、门窗表/材料表与平面图实有数量自动对账、天正建筑（`TArch`）无代理线框时回退提取墙/门窗/柱/轴线/标高。
  - **机加工质检模式（`--domain mcad`）**：自动拆解形位公差特征控制框（GD&T `TOLERANCE`）、识别 `ISO 286`（如 `H7/g6`）轴孔配合公差与表面粗糙度信息。

![一秒抓出手改假尺寸并无损回写原生 DWG 红线批注实测](./docs/screenshots/audit_tamper_showcase_zh.jpg)

### 3️⃣ 两版图纸「智能找茬」+ 自动画 CAD 修订云线红线图
- 甲方或设计院发来新版图纸不说改了哪？`diff` 提供**三层空间+语义对比**，哪怕新版整张图被人平移或微调过位置，开启 `--auto-align`（RANSAC 自动几何配准）与 `--tol` 工程容差也能精准对齐，秒级输出**新增 / 删除 / 修改清单**，并自动生成带**标准波浪修订云线（`DIFF_REVCLOUD`）的红线矢量 PDF 或高清对比图**！

![两版图纸自动配准找茬与标准波浪修订云线红线图实测](./docs/screenshots/diff_redline_showcase_zh.jpg)

### 4️⃣ 免装几 GB 软件：高清看图、一图 30 框自动拆图 & 中文可搜索矢量 PDF
- **一图多框秒拆独立图纸（`--split-frames`）**：国内设计院最爱在一个 DWG 模型空间里排几十张子图框——一条命令自动识别全部图框，批量拆成单张高清 JPG 或多页独立 PDF。
- **出版级渲染质量**：完整支持 `.ctb / .stb` 打印样式表（线宽与颜色映射）、PaperSpace 多视口异形裁剪、真矢量填充花纹（`ANSI31` 斜线、`AR-CONC` 混凝土、砂石等）、合并单元格表格与动态字段、`UCS` 歪斜图纸自动摆正，提供白底打印、CAD 经典黑底、纯黑白多套主题。
- **Ctrl+F 直接搜中文的真矢量 PDF / 分层 SVG**：内置纯 Rust 中文字体自动发现与字形子集化（`ToUnicode` CMap），导出的 PDF 放大一万倍不模糊，且文字可直接复制、可被下游知识库 RAG 直接检索！

### 5️⃣ 非破坏性 AI 批注回写原生 `.dwg` / `.dxf`
- 审完图不用人工再去 CAD 里画圈打字：`annotate` 直接把审图意见（或自动抓取的假尺寸异常 `--include-audit`）画成醒目的修订云线 + 引线说明，写到专属图层 `AI_REVIEW_NOTES` 并生成新的 `.dwg` 或 `.dxf` 副本，**严禁覆盖原文件**，设计师用 AutoCAD 打开即看即改。

### 6️⃣ 市政/水电总平图秒变「高德 / OSM 卫星交互地图」
- 几十兆的道路桥梁、厂区管网、水电站施工总布置图，`render --tiles --gcp` 一键切出 Web 深缩放瓦片金字塔与 GeoJSON，自动叠上高德卫星底图或 OpenStreetMap，浏览器打开就像在线地图一样丝滑拖拽缩放。

### 7️⃣ 百张套图多核秒级建库 & 跨图全局搜索
- 把整个工程目录几百张 `.dwg` 丢给 `inspect ./drawings -o ./catalog`，多核并行几秒建完图纸目录库；随后用 `query ./catalog --text "C30|消防泵|DN150" --regex` 瞬间跨百张图纸定位目标构件与精确坐标框。

### 8️⃣ 专克真实世界的「疑难杂症图纸」（工业级鲁棒性）
- **零配置识钢筋**：自动扫描图纸同目录随附的 `.shx` 字体，靠**字形笔画几何拓扑**精准还原一级～四级钢筋符号 `Φ(Ⅰ～Ⅳ)`，绝不把普通中文大字体误判成钢筋码。
- **五国标准标题栏 + 无竖线「三线表」通吃**：四角/四边拓扑锚定，原生支持 **中文国标（GB）、英文（ANSI/ISO）、德文（DIN）、日文（JIS）、韩文（KS）** 标题栏提取，连机械/设备图里常见的无竖线开放式**「三线表」**与 R2018+ 多行块属性都能完整抽成结构化二维表。
- **所见即所得 & 绝不轻易崩图**：被 `WIPEOUT` 白底遮罩盖住的废弃旧文字/旧图形自动剔除（需要历史取证时可加 `--include-occluded` 调取）；遇到未知的第三方自定义 ObjectARX 实体自动容错跳过，在 **1,050+ 张跨行业公开真图与 900+ 张大型工程图**上实测稳如磐石。

---

## 💬 装好之后，你可以直接这样跟 AI 说话

把 `maiyulao-cad` 配进 Claude Code / Cursor / Cherry Studio 后，直接把图纸路径丢给 AI：

- 📐 **算量出清单**：*“读取 `./一层平面图.dwg`，帮我统计所有门窗图块型号和数量、各图层墙线总长度、以及所有闭合房间的净面积，导出成 CSV 表格并给我汇总报告。”*
- 🕵️ **审图抓假尺寸**：*“对 `./钢结构节点图.dwg` 做一次完整工程审图，重点查有没有手改过数值的假尺寸标注，把有问题的地方标上红圈批注另存为 `审图意见版.dwg`。”*
- 🔄 **两版图纸找改动**：*“对比 `./初设版.dwg` 和 `./施工图版.dwg`，列出所有删改过的文字、图块和管线，并导出一份带修订云线的 `变更红线对比.pdf`。”*
- 🗂️ **一图多框拆图转 PDF**：*“这个 `./全套暖通施工图.dwg` 模型空间里排了二十多张图框，帮我按图框自动拆成单独的中文可搜索矢量 PDF，顺便把每张子图的图名和图号列个目录给我。”*
- ⚙️ **机加工图纸提参数**：*“用机械模式分析 `./主轴箱零件图.dwg`，把标题栏、技术要求、所有尺寸公差、形位公差（GD&T）和配合代号整理成首件检验清单。”*

---

## 🧩 专为 AI Agent 设计的 7 大正交原语架构

不搞几十个碎片化工具把大模型上下文塞爆——全系统高度浓缩为 **7 个像乐高一样自由组合的正交核心动词**（CLI 与 MCP 完全一致）：

```mermaid
flowchart LR
  DWG["📄 任意 .dwg / .dxf<br/>或整套图纸文件夹"] --> INS["1. inspect<br/>读全局目录/标题栏/表格/拆子图框"]
  INS --> QRY["2. query<br/>搜文字/查坐标/以例找同"]
  INS --> MEA["3. measure<br/>算长度/数图块BOM/闭合环净面积"]
  INS --> AUD["5. audit<br/>抓手改假尺寸/建筑轴网/机械GD&T"]
  DWG --> DIF["6. diff<br/>两版图纸配准找茬 + 云线红线图"]
  QRY & MEA & AUD --> REN["4. render<br/>局部高清图 / 矢量PDF / SVG / 卫星瓦片"]
  AUD & DIF --> ANN["7. annotate<br/>新建、编辑和批注 DWG / DXF"]
```

| 核心动词 | 一句话定位 | 最常用能力 |
| :--- | :--- | :--- |
| **`inspect`** | **先看目录再动刀** | 秒出布局、图层、五语种标题栏、设计说明、原生表/线框表/三线表、子图框坐标；传文件夹则并行建全文索引 |
| **`query`** | **精准定位与搜寻** | 正则搜字、按图层/块名/坐标框过滤、`ANY_TEXT` 无损翻页、`--like-bbox` 炸碎散线符号以例找同 |
| **`measure`** | **算量与面积引擎** | 图块 BOM 清单、图层线长、闭合环净面积、双层置信 `m²`、多比例尺 `scale_zones`、`--gap-tol` 吸微缝、导 CSV |
| **`render`** | **全能高清输出器** | 按后缀自动出高清裁图 JPG/PNG、中文可搜索矢量 PDF、分层 SVG、`--split-frames` 拆图、`--tiles` 卫星地图瓦片 |
| **`audit`** | **客观审图质检员** | 抓手改假尺寸（文本 vs 几何）、引线指向绑定、`--domain aec`（建筑轴网/表图核对/天正）、`--domain mcad`（机械公差） |
| **`diff`** | **版本对比找茬王** | 平移不变容差 + `--auto-align` 自动配准比对增删改，直出 CAD 修订云线红线 PDF / JPG |
| **`annotate`** | **绘图、移块和批注** | 用 `--create` 从 JSON 新建二维图纸，或用 `--edit` 移动、复制、旋转、等比缩放和删除独立图元。审图批注可写入新 `.dwg` / `.dxf` 的专属图层 |

---

## 🚀 30 秒极速安装

### 方式 1：独立单文件二进制（最推荐 · 零 Python / 零 Node 依赖）

**Linux / macOS / Android (Termux) 一键安装：**
```bash
curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
```

**国内镜像秒速安装：**
```bash
curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | GH_PROXY=https://gh-proxy.com sh
```

**Windows (PowerShell) 一键安装：**
```powershell
irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
```

**[下载 v11.4.0](https://github.com/daugf2527/maiyulao-cad/releases/tag/v11.4.0)**

[Windows x64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-windows-x86_64.zip) · [Windows 7 SP1 x64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-windows-x86_64-win7.zip) · [macOS Apple Silicon](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-darwin-arm64.tar.gz) · [macOS Intel](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-darwin-x86_64.tar.gz) · [Linux x64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-linux-x86_64.tar.gz) · [Linux ARM64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-linux-aarch64.tar.gz) · [Android ARM64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-android-aarch64.tar.gz)

[Linux x64 MCPB](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-11.4.0.mcpb) · [SHA-256](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/SHA256SUMS.txt)

### 方式 2：前端 / Python / Rust / Docker 生态一键装

```bash
# Node.js（首次 postinstall 从 GitHub Releases 拉取并校验对应平台原生二进制；
# 内网离线环境可预先设置 MAIYULAO_CAD_BINARY_PATH=/path/to/maiyulao-cad 或 MAIYULAO_CAD_SKIP_DOWNLOAD=1）
npx github:daugf2527/maiyulao-cad doctor
npm install -g github:daugf2527/maiyulao-cad

# Python (预编译纯 Rust PyO3 Wheel，<=200 行薄封装，运行期 100% 纯离线)
python -m pip install -U maiyulao-cad

# Rust Cargo 源码安装
cargo install --git https://github.com/daugf2527/maiyulao-cad --no-default-features --features cli --bin maiyulao-cad

# Docker (解压后约 ~195 MB：debian:bookworm-slim + ~91 MB fonts-noto-cjk 中文字体 + <= 23 MiB CLI；无 ODA / 无 Xvfb)
docker build -t maiyulao-cad .
docker run --rm -v "$PWD:/work" maiyulao-cad inspect /work/drawing.dwg --json
```

---

## 🔌 AI Agent 与 MCP 一键接入

### Claude Code 官方插件市场一键装（含专业读图 Skill 技能包 + 原生 MCP）
```bash
claude plugin marketplace add daugf2527/maiyulao-cad
claude plugin install maiyulao-cad@maiyulao-cad
```

### Cursor / Windsurf / Claude Desktop / Cherry Studio / Cline 通用 MCP 配置
在客户端的 MCP 配置文件中加入这 5 行即可（纯 Rust 原生进程，零 Python 环境报错）：
```json
{
  "mcpServers": {
    "maiyulao-cad": {
      "command": "maiyulao-cad",
      "args": ["mcp"]
    }
  }
}
```
> 默认加载最精简高效的 7 大核心工具（`--profile core`）；如需开启垂直专业扩展工具，将参数改为 `["mcp", "--profile", "aec"]`、`"mcad"` 或 `"full"`。

### Trae 一键导入（国内版 `Trae CN` / 国际版 `Trae`）
- **Trae CN（国内版）**：点击或复制链接到浏览器地址栏回车即可拉起客户端导入：
  `trae-cn://trae.ai-ide/mcp-import?type=stdio&name=maiyulao-cad&config=eyJjb21tYW5kIjoibWFpeXVsYW8tY2FkIiwiYXJncyI6WyJtY3AiXX0%3D`
- **Trae（国际版）**：
  `trae://trae.ai-ide/mcp-import?type=stdio&name=maiyulao-cad&config=eyJjb21tYW5kIjoibWFpeXVsYW8tY2FkIiwiYXJncyI6WyJtY3AiXX0%3D`

---

## 🛠️ 命令行与 SDK 实战速查

### 命令行 CLI 常用操作
```bash
# 0. 环境与字体自检
maiyulao-cad doctor --json

# 1. 读图纸全貌（标题栏/说明/表格/图层）并生成带坐标网格的缩略预览图
maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json

# 2. 正则跨图层搜字 / 查门窗图块实例 / 炸碎散线符号“以例找同”计数
maiyulao-cad query drawing.dwg --text "C30|DN100|Φ\(Ⅲ\)" --regex --json
maiyulao-cad query drawing.dwg --instances --block "DOOR*" --json
maiyulao-cad query drawing.dwg --like-bbox 100,200,150,250 --json

# 3. 工程算量导出 CSV / 提取闭合房间净面积（按 1 个图纸单位修补间隙）
maiyulao-cad measure drawing.dwg --only blocks --json
maiyulao-cad measure drawing.dwg --layout Model --only lengths --json
maiyulao-cad measure drawing.dwg --csv-dir ./bom_csv --json
maiyulao-cad measure drawing.dwg --loops --min-area 1.0 --gap-tol 1.0 --json

# 4. 高清局部裁图 / 导出全布局可搜索中文矢量 PDF / 矢量 SVG / 自动拆多图框 / 切 GIS 瓦片
maiyulao-cad render drawing.dwg -o detail.jpg --norm 0.2,0.1,0.6,0.5 --theme light --ctb plot.ctb --json
maiyulao-cad render drawing.dwg -o out.pdf --layout all --json
maiyulao-cad render drawing.dwg -o out.svg --json
maiyulao-cad render drawing.dwg -o ./sheets --split-frames --json
maiyulao-cad render site_plan.dwg -o ./tiles --tiles --min-zoom 0 --max-zoom 4 --json

# 5. 审图抓手改假尺寸（可选挂建筑 aec 或机械 mcad 专业包）
maiyulao-cad audit drawing.dwg --domain aec --with-axes --json

# 6. 两版图纸自动配准找茬并输出修订云线红线 PDF
maiyulao-cad diff v1.dwg v2.dwg --tol 0.5 --auto-align -o redline.pdf --json

# 从零创建可编辑平面图，再单独测量外轮廓
maiyulao-cad annotate --create examples/apartment.json -o apartment.dwg --json
maiyulao-cad measure apartment.dwg --layer AREA --loops --json

# 7. 把审图批注与假尺寸告警无损写回新 .dwg 文件
maiyulao-cad annotate drawing.dwg -o reviewed.dwg --note "1200,850,核对梁高与配筋" --include-audit --json
```

[平面图示例](examples/apartment.json) 的外轮廓是 10 米 × 7.2 米，包含墙体，面积为 72 平方米。[绘图指南](examples/drawing.md) 包含 JSON 字段、MCP 调用和 Python 示例。

[详图样例](examples/detail-sheet.json) 演示了带孔实体填充、椭圆、样条、多行文字、命名尺寸样式和布局视口。用 `annotate --create examples/detail-sheet.json -o detail.dwg --json` 建图，再用 `render detail.dwg --layout "Detail Sheet" -o detail.jpg` 查看纸空间。

要单独移动其中一扇门，先用 `query apartment.dwg --instances --layout Model --no-rotate --json` 获取版本、句柄和原始块名，再按指南生成 `moves.json`，执行 `annotate apartment.dwg --edit moves.json -o moved.dwg --json`。输出须为同格式新文件。仅图块移动，墙洞和尺寸保持原位，需渲染复核。

### 重复算量

只统计图块用 `--only blocks`，只统计模型空间线长用 `--layout Model --only lengths`。两者都跳过闭环求解。MCP 的 `cad_measure` 接受相同的 `only` 值。同一进程内，先做一次默认的完整模型算量，后续查询可复用闭环和分层面积。更换单位或比例尺只需重新换算。图层、区域、吸附间隙和非默认可见性会独立计算。

要让多次 CLI 调用共享结果，可设置 `export CADPEEK_MEASURE_CACHE_DIR="$HOME/.cache/maiyulao-cad"`。请使用私有目录，缓存文件包含原始 JSON。单布局的完整汇总和闭环 JSON 会按命令参数、构建版本、项目设置、主图和外部参照校验。最多保留 32 份，每份最多 4 MiB。降级结果、CSV 导出和保存设置会跳过缓存。取消设置即可停用，删除该目录下的 `measure-v1` 可清空缓存。

### Python SDK（超薄 PyO3 原生绑定）
```python
from cadpeek import (
    inspect_cad, query_entities, block_instances, extract_loops,
    stats_drawing, crop_cad, export_pdf, export_svg,
    audit_drawing, diff_drawings, annotate_drawing,
)

info = inspect_cad("drawing.dwg")
print(info["active_layout"], info["layouts"], len(info["texts"]), info["title_block"])

walls = query_entities("drawing.dwg", layers=["WALL"], offset=0, limit=200)
blocks = block_instances("drawing.dwg", offset=0, limit=100)
loops = extract_loops("drawing.dwg", min_area=1.0, gap_tol=1.0)
stats = stats_drawing("drawing.dwg")
export_pdf("drawing.dwg", "output.pdf", layout="all")
report = audit_drawing("drawing.dwg")
```

### Node.js 调用
```js
const cad = require("maiyulao-cad");

const info = cad.inspect("drawing.dwg");
console.log(info.inspect.ok, info.inspect.active_layout, info.inspect.title_block);

const renderMeta = JSON.parse(cad.run(["render", "drawing.dwg", "-o", "out.pdf", "--layout", "all", "--json"]));
const takeoff = JSON.parse(cad.run(["measure", "drawing.dwg", "--json"]));
```

---

## 量算验证与限制

发版前在 15 份公开 DWG 上对比了量算、闭环和审计三个入口。相邻两个专项版本的 45 对输出逐字节一致。这项检查用于发现回归，三个入口会共享几何计算。

历史样本中有 523 份 DXF，其中 364 份有稳定的独立面积参照。300 份非零结果在容差内，46 份双方均为零，**18 份超出容差**。其余 159 份缺少稳定参照。关键工程量请核实单位、原图边界和降级提示。`net_area_error` 中的输出舍入差只反映最后一步舍入，整体几何误差仍需独立复核。

[验证记录与待核实范围](./docs/scene_ir_worklist.md) · [分层复核方法](./docs/layer_review.md)

### 性能开销、离线运行与容器体积可复现说明

- **耗时分布与内存预算**：在 2,242 份评估图纸路径（单进程单 Rayon 线程）上，`inspect` / `query` 中位耗时约 `0.21 秒`（`measure --only lengths` 中位约 `0.51 秒`，523 份 DXF `measure` 中位约 `0.21~0.25 秒`）。对于包含数千至上万闭合环的复杂工程图（例如含 17,650+ 环的 `canteen.dwg`），平面构面与奇偶布尔净面积求解单图耗时约 `10~35 秒`、单进程峰值 RSS 约 `340~400 MiB`。不需要面积时请使用 `--only blocks` 或 `--only lengths` 跳过构面求解；批量并发处理大图时可通过 `CADPEEK_WORKING_SET_MB` 与 `MAIYULAO_CAD_MAX_EXPANDED` 管控内存与展开预算。可复现基准脚本入口：[`scripts/eval/action_sweep.py`](./scripts/eval/action_sweep.py)、[`scripts/eval/scale_baseline.py`](./scripts/eval/scale_baseline.py)、[`scripts/eval/curve_regression.py`](./scripts/eval/curve_regression.py)、[`scripts/run_public_dwg_suite.py`](./scripts/run_public_dwg_suite.py)。
- **离线运行边界**：Rust 单文件 CLI（CI 门禁 `<= 23 MiB`）与 Python 预编译 PyO3 Wheel 在**运行期 100% 纯离线**，零云端请求、零外部转换器依赖。`npm install` 首次执行 `postinstall` 时会从 GitHub Releases 下载并校验对应平台的原生二进制（支持 SHA-256 强制核验）；纯内网离线环境可通过设置 `MAIYULAO_CAD_BINARY_PATH=/path/to/maiyulao-cad` 或 `MAIYULAO_CAD_SKIP_DOWNLOAD=1` 预置本地二进制。
- **Docker 镜像实际体积**：[`Dockerfile`](./Dockerfile) 基于 `debian:bookworm-slim`（约 `75 MB`）并安装 `fonts-noto-cjk`（解压约 `91 MB`，用于无头环境中文矢量 PDF 与栅格文字渲染）及 `<= 23 MiB` 的裁剪版 `maiyulao-cad` 二进制，`docker build` 本地解压后镜像体积约 `190~210 MB`（若仅处理纯英文图纸、移除 `fonts-noto-cjk` 则约 `100 MB`）。

---

## 后续工作

优先验证复杂曲线的多交点和贴边关系，扩大可保留边来源的开源构面范围，并复核混合曲边的整体面积误差。

---

## ⭐ 觉得有用？点个 Star 不迷路！

如果「卖鱼佬看图王」帮你省下了装几 GB CAD 的麻烦，或者帮你的 AI Agent 真正读懂了第一张工程图纸，欢迎在右上角点亮一颗 **Star ⭐** 并分享给身边的工程师与开发者朋友！

- **开源协议**：[MIT License](./LICENSE)（自由商用、私有化集成无忧）
- **版本日志**：[CHANGELOG.md](./CHANGELOG.md)
- **交流反馈 QQ 群**：`450053762`

## 致谢

感谢 [LINUX DO](https://linux.do) 社区佬友们的反馈与支持。
