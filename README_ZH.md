<div align="center">

# 🐟 卖鱼佬看图王 (Maiyulao CAD)

**零依赖纯 Rust CAD（`.dwg` / `.dxf`）极速看图、AI 算量 BOM、工程审图、矢量 PDF/SVG 与 MCP 工具引擎**
**Zero-AutoCAD · Zero-ODA · Pure-Rust DWG/DXF Parser, Renderer, BOM Takeoff & AI Agent MCP Server**

[![Release](https://img.shields.io/github/v/release/daugf2527/maiyulao-cad?include_prereleases&color=2ea44f)](https://github.com/daugf2527/maiyulao-cad/releases)
[![CI](https://img.shields.io/github/actions/workflow/status/daugf2527/maiyulao-cad/ci.yml?label=CI)](https://github.com/daugf2527/maiyulao-cad/actions)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/内核-纯%20Rust%20~19MB-orange)](./rust/cadpeek_rs)
[![MCP Ready](https://img.shields.io/badge/MCP-Claude%20%7C%20Cursor%20%7C%20Codex%20%7C%20Windsurf-6f42c1)](#claude-code-插件claude-plugin与原生纯-rust-mcp)
[![Platforms](https://img.shields.io/badge/全平台-Win%20%7C%20Mac%20%7C%20Linux%20%7C%20Android-0969da)](#-全渠道安装方式)

[English](./README.md) | **简体中文**

</div>

---

> ### 🤖 不会安装配置？直接把下面这句话发给你的 AI 工具！（One-Sentence Auto-Setup Prompt）
>
> 适用于 **Claude Code / Cursor / Codex / Windsurf / Cline / Roo Code / Trae / OpenCode / Antigravity / Cherry Studio** 等任意 AI 编程/办公工具：
>
> **中文（直接复制发送）：**
> ```text
> https://github.com/daugf2527/maiyulao-cad 帮我下载好，配置到当前 AI 工具内当成 MCP 工具或者 CLI 命令工具；配置完成后，你自己找一份（或生成一份）CAD 图纸文件自己测试一遍，后续要教我怎么使用。
> ```
>
> **English (copy & paste straight into your AI tool):**
> ```text
> Download https://github.com/daugf2527/maiyulao-cad and configure it inside this AI tool as an MCP server or CLI tool. After setup, find (or generate) a sample CAD drawing file to test it yourself, and then teach me how to use it step by step.
> ```

---

## 🔥 为什么需要「卖鱼佬看图王」？

想让 AI 读真实工程 `.dwg` 图纸做 **BOM 算量、审图校核、自动报价或批量转 PDF**，几乎所有人都会踩进三个大坑：
1. **商业 DWG SDK 动辄一年 $7,000+ 美金授权**，还绑定沉重的 Windows/C++ 环境。
2. **传统开源拼装栈（~487 MB ODA + Qt + ezdxf + PyMuPDF）** 兼容性差、读新版 DWG 容易空白或中文乱码，20 MB+ 施工总图动辄卡死超时。
3. **纯视觉大模型"肉眼看图"必出幻觉**——小字看不清、嵌套块/阵列漏数、房间面积靠猜、被篡改的假尺寸标注完全查不出来。

**卖鱼佬看图王（`maiyulao-cad`）** 直接给 AI 装上一套**通用、确定性、零幻觉的 CAD「眼睛 + 卡尺 + 计算器」**：仅一个 **~19 MB 纯 Rust 单文件二进制**（只依赖 `libc/libm`），**免 AutoCAD、免 ODAFileConverter、免 Xvfb、免 500 MB Python/Qt 运行时**，原生直读二进制 `.dwg`（R12–R2018+ / AC1009–AC1032）与 `.dxf`！

**核心适用场景：** 建筑 / 结构 / 弱电 / 机电 / 水电 / 市政 / 机械施工图 AI 审图 · BOM 工程量清单自动算量（块计数 / 管线长度 / 闭合房间净面积 `loops`）· 多图框自动拆图与批量建库检索 · 两版本图纸修订云线红线对比 · 无头服务器 DWG 批量转中文可搜索矢量 PDF/SVG · 工程总图叠加高德 / OSM 卫星地图瓦片金字塔。版本更新记录见 [CHANGELOG.md](./CHANGELOG.md)。

![卖鱼佬看图王 公开 DWG 渲染实测展示](./docs/showcase_public.jpg)

---

## ✨ 核心特性

- **v9.0.0 全新统一 `RichSceneIR` 架构 + 7 大正交 AI 原语**：
  - 单一真源 **`RichSceneIR`** 统一驱动光栅图、矢量 PDF、SVG 与瓦片四大后端（净删 9,447+ 行重复代码），新增 `SORTENTSTABLE`（`DRAWORDER` 叠放顺序）、嵌字/嵌形复杂线型、多边形裁剪 `RasterImage` 贴图、异形 PaperSpace `VPCLIP`、`OLE2FRAME` 嵌入表渲染兜底、`MTEXT` 内联 `\H` 与自动折行、14 种全纯矢量 GD&T 形位公差框，以及 **PDF 1.5 OCG 可开关图层树**。
  - **面向 AI Agent 收敛为 7 大正交核心动词**（`inspect` / `query` / `measure` / `render` / `audit` / `diff` / `annotate`，保留全部旧命令向后兼容），内置动态 MCP 协议协商与零领域耦合的 **上下双行/引线标注聚类（`callout_clusters`）**。
  - **通用算量、配准与可插拔行业套件**：支持炸碎散线图块“以例找同”计数（`query --like-bbox`）、异位/异比例 RANSAC 自动对齐对比（`diff --auto-align`）、无坐标施工图控制点四参数套合卫星图与 GeoJSON 导出（`render --tiles --gcp`）、原生二进制 `.dwg` 批注写回与拆图，以及按需启用的 `--profile aec`（轴网/表图对账/叠合碰撞/天正 `TCH_*`）与 `--profile mcad`（GD&T/GB/T 1800/ISO 286 孔轴配合/粗糙度/倒角/螺纹）。
- **~19 MB 独立单文件二进制（仅依赖 `libc / libm`）**：彻底替代传统 ~487 MB 巨无霸依赖栈（`ODAFileConverter + Qt + ezdxf + PyMuPDF + Shapely + NumPy`），体积瘦身 **25×**、实测提速 **5×～25×**，20 MB+ 超大地形管网图 2–4 秒出图绝不卡死。
- **高保真无头 2D 渲染与可检索矢量 PDF**：
  - `acadrust` 原生直读二进制 DWG/DXF，`tiny-skia + fontdue` 无头光栅渲染，`krilla` 纯 Rust 导出矢量 PDF（自动中文字体子集化 + `ToUnicode` CMap，中文可直接复制检索）。
  - 完整支持 PaperSpace 多视口（`VIEWPORT`）裁剪、`.ctb` 打印样式表、虚线/点划线/中心线、`HATCH` 真矢量填充花纹（`ANSI31–38`、`AR-CONC`、`AR-SAND`、`GRAVEL`、`EARTH` 等）与纯色/渐变真彩填充、合并单元格 `ACAD_TABLE`（含 `FIELD` 公式字段还原）、`MULTILEADER` 引线箭头、`Wipeout` 白底遮罩、`XClip` 裁剪、镜像 OCS（`Z = -1`）与 `$UCSXDIR` 倒斜图自动旋正。
  - **中文工程图深度适配**：`\M+5` GBK、`\U+` Unicode、钢筋符号 `%%130–134`、`%%u`/`\L` 下划线、MTEXT 内联 `\C` 颜色覆盖与花括号作用域解析、竖排单字中文拼接。
- **结构化提取、工程审图与版本红线对比**：
  - `inspect` / `search`：一键导出文本、尺寸标注、`ACAD_TABLE` 原生表格与线框表、图层、布局与外参 JSON，直接喂给大模型/AI Agent。
  - `frames`：多图框自动识别并批量拆分单张图片或多页 PDF。
  - `audit`：尺寸篡改审计、`rstar` R*-tree 引线语义绑定、`i_overlay` 平面断线缝合与净面积交叉核验（彻底突破旧版 8,000 线段上限）。
  - `stats`：按块与图层统计工程长度/闭合面积并导出 Excel 友好 UTF-8-SIG CSV。
  - `diff`：三层几何/语义版本对比，自动绘制 CAD 修订云线红线图（JPG / 矢量 PDF）。
- **AI Agent 开箱即用**：内置 **MCP Server**（`stdio` / `streamable-http`）与进程隔离 **FastAPI** 微服务（`cadpeek-mcp` / `cadpeek-serve`）。

---

## 🚀 全渠道安装方式

### 1. 独立单文件二进制（强烈推荐 · 零 Python / 零 Node 依赖）

**Linux / macOS / Android（Termux）一键安装（自动识别平台与架构）：**
```bash
curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
```

**国内镜像加速一键安装：**
```bash
GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
```

**Windows（PowerShell）：**
```powershell
irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
```

**四端六架构预编译包（全平台自动识别系统中文字体，零配置开箱渲染中文）：**
前往 [GitHub Releases](https://github.com/daugf2527/maiyulao-cad/releases) 直接下载：
- **Windows**：`windows-x86_64.zip`（自动识别微软雅黑 `msyh.ttc` / 黑体）
- **macOS**：`darwin-arm64.tar.gz`（Apple Silicon）& `darwin-x86_64.tar.gz`（Intel，自动识别苹方 `PingFang.ttc` / 华文黑体）
- **Linux**：`linux-x86_64.tar.gz` & `linux-aarch64.tar.gz`（自动识别 Noto CJK / 文泉驿）
- **Android**：`android-aarch64.tar.gz`（原生运行于 Termux / Waydroid / `adb shell` 或集成进安卓 App，自动识别 `/system/fonts/NotoSansCJK-Regular.ttc`）

### 2. Node.js（`npm` / `npx`）

```bash
# 直接通过 GitHub 体验（立即可用）
npx github:daugf2527/maiyulao-cad doctor

# 发布到 npm 后全局安装（国内可加 GH_PROXY=https://gh-proxy.com 加速下载二进制）
npm install -g maiyulao-cad
maiyulao-cad inspect drawing.dwg --json
```

### 3. Python（`pip` · 含 Python SDK / MCP / FastAPI）

```bash
# 直接从 GitHub 安装（纯 Rust PyO3 轻量核心，无需安装笨重传统 Python/ODA 依赖）
pip install "git+https://github.com/daugf2527/maiyulao-cad.git"

# 发布到 PyPI 后直接安装（可选 [server] 启 MCP / FastAPI，[legacy] 启传统 ezdxf/PyMuPDF 兼容回退）
pip install maiyulao-cad
pip install "maiyulao-cad[server]"
```

### 4. Rust（`cargo`）

```bash
cargo install --git https://github.com/daugf2527/maiyulao-cad --no-default-features --features cli --bin maiyulao-cad
```

### 5. Docker（零 ODA / 零 Xvfb，~80 MB 纯 Rust 极简镜像）

```bash
docker build -t maiyulao-cad .
docker run --rm -v "$PWD:/work" maiyulao-cad inspect /work/drawing.dwg --json
docker run --rm -i -v "$PWD:/work" maiyulao-cad mcp
```

### 6. 源码编译

```bash
git clone https://github.com/daugf2527/maiyulao-cad.git
cd maiyulao-cad/rust/cadpeek_rs
cargo build --release --no-default-features --features cli --bin maiyulao-cad
./target/release/maiyulao-cad doctor
```

---

## 🛠️ 快速上手

### 命令行 CLI

```bash
# 1. 环境与内置纯 Rust 引擎自检
maiyulao-cad doctor

# 2. 解析图纸结构/文字/表格/标注，并输出带坐标标尺的预览图
maiyulao-cad inspect drawing.dwg --preview preview.jpg --grid --json

# 3. 正则检索文字/钢筋符号/表格，并返回精准裁剪坐标
maiyulao-cad search drawing.dwg "C30|Φ\(Ⅲ\)" --json

# 4. 高清出图或局部放大（支持世界坐标、[0..1] 归一化坐标、白底/暗黑/黑白主题、.ctb 样式）
maiyulao-cad crop drawing.dwg -o full.jpg --max-px 1600 --theme light
maiyulao-cad crop drawing.dwg --norm 0.2,0.1,0.6,0.5 --grid -o detail.jpg

# 5. 导出中文可搜索的纯矢量 PDF（支持 --layout all 全部布局多页导出）
maiyulao-cad pdf drawing.dwg -o out.pdf --layout all

# 6. 多图框自动拆图（单张 JPG 或多页 PDF）
maiyulao-cad frames drawing.dwg --export-dir ./sheets --pdf sheets.pdf

# 7. 工程审图（尺寸篡改识别、引线绑定、断线缝合与面积核验）
maiyulao-cad audit drawing.dwg --json

# 8. 块与图层工程量统计并导出 UTF-8-SIG CSV
maiyulao-cad stats drawing.dwg --csv-dir ./csv --json

# 9. 两版本对比 + CAD 修订云线红线图（PDF / JPG）
maiyulao-cad diff v1.dwg v2.dwg --pdf redline.pdf --jpg redline.jpg

# 10. GIS 瓦片金字塔 + Leaflet 交互地图浏览（AcDbGeoData + R*-Tree）
maiyulao-cad tile drawing.dwg -o ./tiles --min-zoom 0 --max-zoom 4 --format png

# 11. 多图框识别与按图框批量拆图（JPG / 矢量 PDF）
maiyulao-cad frames drawing.dwg --json
maiyulao-cad crop drawing.dwg --split-frames -o ./split_jpgs
maiyulao-cad pdf drawing.dwg --split-frames -o ./split_pdfs

# 12. 多核并行批量建库与跨图纸秒级检索
maiyulao-cad batch ./drawings -o ./catalog --recursive
maiyulao-cad catalog-search ./catalog "C30" --json

# 13. AI Agent 原生参数自省（schema）与标准 Skill 指南
maiyulao-cad schema
maiyulao-cad schema crop
# Agent 读图标准作业规范见 skills/maiyulao-cad/SKILL.md

# 14. 像素标签框、矢量 SVG、客观图纸体检与无损审图批注
maiyulao-cad crop drawing.dwg -o crop.jpg --labels-json labels.json --json  # 导出带像素坐标的标签 JSON
maiyulao-cad svg drawing.dwg -o drawing.svg --json                      # 按图层分组的纯矢量 SVG
maiyulao-cad health drawing.dwg --json                                  # 0-100 客观工程图纸体检评分与分级
maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note "100,200,核对净距" --include-audit --json  # UTF-8 与 PaperSpace 安全

# 15. v9.0.0 7 大正交核心原语、以例找同、行业套件与纯 Rust 原生 MCP
maiyulao-cad mcp                                                        # 默认 7 工具纯 Rust stdio MCP（可选 --profile core|aec|mcad|full）
maiyulao-cad query drawing.dwg --like-bbox 100,200,150,250 --json       # 炸碎散线图块以例找同计数（旋转/镜像/尺度不变）
maiyulao-cad measure drawing.dwg --loops --min-area 1.0 --json          # 工程量 BOM + 闭合房间净面积 area_m2 与环内文本绑定
maiyulao-cad render drawing.dwg -o out.pdf --json                       # 按后缀自动路由光栅 JPG / OCG 图层 PDF / SVG / 瓦片 / GeoJSON
maiyulao-cad audit drawing.dwg --domain aec --with-axes --json          # 可插拔 AEC（轴网/表图对账/天正）或 --domain mcad（GD&T/ISO 286）
maiyulao-cad diff old.dwg new.dwg --auto-align -o redline.pdf --json    # RANSAC 自动配准对比 + 修订云线红线图
maiyulao-cad annotate drawing.dwg -o reviewed.dwg --note "100,200,核对" --json  # 原生二进制 .dwg / .dxf 批注写回
```

### Claude Code 插件（`.claude-plugin`）与原生纯 Rust MCP

一键安装 Claude Code 插件（内置 `skills/maiyulao-cad` 技能与原生 `maiyulao-cad mcp` 服务）：
```bash
claude plugin marketplace add daugf2527/maiyulao-cad
claude plugin install maiyulao-cad@maiyulao-cad
```

或在任意 MCP 客户端中注册零 Python 依赖的原生 `stdio` MCP Server（默认 7 大正交核心工具，可传 `--profile aec` / `mcad` / `full` 按需启用行业与全量工具）：
```json
{
  "mcpServers": {
    "maiyulao-cad": { "command": "maiyulao-cad", "args": ["mcp"] }
  }
}
```

### Python SDK 与 AI Agent / MCP

```python
from cadpeek import (
    inspect_cad, search_cad, crop_cad, export_pdf, export_svg,
    query_entities, list_block_instances, extract_loops,
    compute_health, annotate_drawing,
    audit_drawing, stats_drawing, diff_drawings,
)

info = inspect_cad("drawing.dwg")
print(info["geometry"]["layouts"], info["text_count"], len(info["tables"]))

entities = query_entities("drawing.dwg", layers=["WALL"], limit=200)
loops = extract_loops("drawing.dwg", min_area=1.0)
export_pdf("drawing.dwg", "output.pdf", layout="all")
audit = audit_drawing("drawing.dwg")
```

启动 MCP 服务接入 Claude / Cursor / AI Agent：
```bash
cadpeek-mcp --transport stdio
# 或启动高并发 FastAPI 微服务：
cadpeek-serve --host 127.0.0.1 --port 8765 --workers 2
```

### Node.js 调用示例

```js
const cad = require("maiyulao-cad");

const info = cad.inspect("drawing.dwg");
console.log(info.probe, info.layouts);

cad.crop("drawing.dwg", "preview.jpg", ["--max-px", "1400"]);
cad.exportPdf("drawing.dwg", "out.pdf", ["--layout", "all"]);
```

---

## 📊 实测性能与质量数据

基于 **900+ 张真实工程 DWG/DXF 图纸**（R12–R2018+，最大 41 MB / 48.6 万实体）及 [公开开源 DWG 测试集](./docs/benchmark_public_dwg_suite.md)（Autodesk / LibreCAD / mlightcad）实测：

| 指标 | 传统旧栈（`ODA + ezdxf + PyMuPDF`） | **卖鱼佬看图王（`v9.0.0` 纯 Rust）** |
|---|---:|---:|
| 部署体积 | ~487 MB（Qt + ODA + Python + C++） | **~19 MB** 单文件（仅依赖 `libc/libm`） |
| 900+ 真实 DWG 全量压力测试 | 20 MB+ 大图易超时卡死 | **901 / 901 全通**（中位 **31 ms / 图**） |
| 23.6 MB 地形总图（48.6 万实体） | 超时卡死（>4 分钟未出图） | **~3.4 秒**（等高线 + 148 像素标签 + 一览表全出） |
| 30 张未知图纸随机盲测 | 29 / 30（`222.4 s`） | **30 / 30（`25.6 s`，快 8.7×）** |
| 自动化回归测试 | — | **123 Cargo + 177 Pytest 全绿**（`0` 处非测试 `.unwrap()`） |

---

## 🔧 维护者：自动发布到 PyPI / npm / crates.io

仓库已内置完整的 [.github/workflows/release.yml](./.github/workflows/release.yml) 跨平台发布流水线，推送 `v*` 标签即可自动编译 **Linux (x86_64/aarch64) / macOS (arm64/x64) / Windows (x64)** 五端单文件二进制与 Python Wheels 并同步发版：

1. **GitHub Releases**：自动执行，无需额外配置。
2. **PyPI (`pip`)**：在 PyPI 后台为 `daugf2527/maiyulao-cad` 绑定 Trusted Publisher（Workflow 填 `release.yml`，Environment 填 `pypi`），或在仓库 Secrets 配置 `PYPI_API_TOKEN`。
3. **npm (`node`)**：在仓库 Secrets 添加 `NPM_TOKEN` 后推 tag 自动 `npm publish --access public`。
4. **crates.io (`cargo`)**：在仓库 Secrets 添加 `CARGO_REGISTRY_TOKEN` 后推 tag 自动 `cargo publish`。

---

## 🔍 关键词与检索标签

`卖鱼佬看图王` · `CAD AI Agent` · `AutoCAD MCP Server` · `DWG解析` · `免AutoCAD读DWG` · `免ODA转PDF` · `纯Rust CAD引擎` · `AI审图` · `CAD自动算量` · `BOM工程量清单` · `弱电施工图算量` · `闭合房间面积提取` · `CAD版本对比修订云线` · `DWG转矢量PDF` · `DWG转SVG` · `工程图纸GIS瓦片` · `Claude Code CAD插件` · `Cursor CAD MCP` · `Pure Rust DWG Parser` · `Zero ODA CAD Toolkit`

---

## 📄 开源协议

基于 [MIT License](./LICENSE) 开源。
