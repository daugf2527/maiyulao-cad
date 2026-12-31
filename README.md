<p align="center"><img src="./web/src/assets/brand/logo.svg" width="160" alt="Maiyulao CAD"></p>

# 🐟 Maiyulao CAD (卖鱼佬看图王)

### Read, draw and measure DWG drawings with any AI — no AutoCAD, no TianZheng, works with DeepSeek

**Free and open source · Works with any AI tool · Windows, macOS, Linux and Android phones · Drawings never upload**

<p>
  <a href="https://github.com/daugf2527/maiyulao-cad/actions/workflows/ci.yml"><img src="https://github.com/daugf2527/maiyulao-cad/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/daugf2527/maiyulao-cad/releases/latest"><img src="https://img.shields.io/github/v/release/daugf2527/maiyulao-cad?label=release" alt="Latest Release"></a>
  <a href="https://pypi.org/project/maiyulao-cad/"><img src="https://img.shields.io/pypi/v/maiyulao-cad?label=PyPI" alt="PyPI"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0--only-blue.svg" alt="License: AGPL-3.0-only"></a>
  <a href="https://github.com/daugf2527/maiyulao-cad/stargazers"><img src="https://img.shields.io/github/stars/daugf2527/maiyulao-cad?style=flat" alt="GitHub Stars"></a>
</p>

**English** | [简体中文](./README_ZH.md) · [Download](https://github.com/daugf2527/maiyulao-cad/releases/latest) · [Docs](./docs/README.md) · [Changelog](./CHANGELOG.md) · [Contributing](./CONTRIBUTING.md) · [Security](./SECURITY.md) · [Code of Conduct](./CODE_OF_CONDUCT.md)

> **💎 Sponsored by [AIPayPro](https://aipaypro.net/go/maiyulao-cad?utm_source=github&utm_medium=readme_en&utm_campaign=maiyulao-cad)** · ChatGPT Plus / Pro top-up on your own account, no password needed, Alipay / WeChat / USDT, instant delivery, 30-day guarantee.
>
> <a href="https://aipaypro.net/go/maiyulao-cad?utm_source=github&utm_medium=readme_en&utm_campaign=maiyulao-cad"><picture><source media="(prefers-color-scheme: dark)" srcset="https://aipaypro.net/brand/aipaypro-logo-v2-on-dark.png"><img src="https://aipaypro.net/brand/aipaypro-logo-v2.png" height="28" alt="AIPayPro"></picture></a>
>
> 👉 [Get started / pricing](https://aipaypro.net/go/maiyulao-cad?utm_source=github&utm_medium=readme_en&utm_campaign=maiyulao-cad) · [Upgrade Plus to Pro with prorated difference](https://aipaypro.net/upgrade?utm_source=github&utm_medium=readme_en&utm_campaign=maiyulao-cad)

> **🚀 Sponsored by [TuanTuan AI](https://tuantuan-ai.app/home)** · Open, stable, and cost-effective AI API gateway supporting relay access to popular models including Claude, OpenAI, Gemini, and DeepSeek — priced as low as 7% of official rates.
>
> 👉 [Get started / API gateway](https://tuantuan-ai.app/home)

No AutoCAD installed and a DWG file you cannot open? A TianZheng drawing that opens as proxy objects, with walls, doors and windows missing? A DWG you cannot view on a Mac? Need to count doors and valves, measure pipe lengths and room areas, catch faked dimensions, batch-convert hundreds of DWG files to PDF, or have AI draw a floor plan or a pressure-piping weld map from scratch? Hand the drawing to your AI — it reads the geometry, blocks, layers and text directly and works from real numbers, not screenshot guesses. And when it draws, it generates a real DWG/DXF you can open, not an image.

One small file of about 21 MB. No AutoCAD, no ODA, no license fee — open source under `AGPL-3.0-only`. Fully local and offline; drawings never leave your machine.

![Maiyulao CAD live renders from real DWG drawings](./docs/showcase_public.jpg)

## See it in action

https://github.com/user-attachments/assets/04b0af93-0294-40e9-92b3-a1fdfdd9d2da

**55-second WebUI recording:** open a DWG in the browser with no AutoCAD installed, and the quantities are taken off automatically on the right. Video not playing here (PyPI, npm, crates.io or an offline copy)? [Watch the video](https://github.com/user-attachments/assets/04b0af93-0294-40e9-92b3-a1fdfdd9d2da).

- **One sentence → a 180 m² three-bedroom floor plan**, drawn and measured by AI: [Zhihu video](https://www.zhihu.com/pin/2116471745997809290)
- **One sentence → a motorcycle engine split into 6 engineering drawings**: [Xiaohongshu video](https://www.xiaohongshu.com/explore/6b21f6cc000000000f03074a)

Both run locally, driven by a Chinese model (DeepSeek).

| Quantity takeoff: block counts, pipe lengths, net room areas | Fake dimension audit: labeled 1500, drawn 1200 — caught | Revision diff: every change as redlines |
| --- | --- | --- |
| ![Quantity takeoff](./docs/screenshots/takeoff_area_showcase.jpg) | ![Fake dimension audit](./docs/screenshots/audit_tamper_showcase.jpg) | ![Revision diff redlines](./docs/screenshots/diff_redline_showcase.jpg) |

## Sound familiar?

- **TianZheng drawing will not open** — it shows proxy objects and the walls, doors, windows and columns are missing. Read it without TianZheng: the 5 main component types (walls, doors, windows, columns, dimensions) decode and can be counted and measured. Honestly, complex TianZheng objects are not all covered; anything it cannot decode is reported, not faked.
- **Batch DWG to PDF** — hundreds of DWG files to convert one by one? Batch-convert them to searchable vector PDFs, split by sheet frame, with drawing numbers and titles listed.
- **How to draw a weld map** — marking every weld on a pressure-piping weld map by hand? Give your AI the isometric or piping drawing and your weld list: AI CAD drawing puts the symbols, leaders and weld numbers where you say, and saves a real DWG/DXF. Honestly, there is no weld recognition: it does not find, number or count the welds by itself. Weld marks that are already blocks can be counted like any other block.
- **DeepSeek drawing CAD** — can DeepSeek draw CAD? Yes. DeepSeek CAD drawing and AI CAD drawing in one sentence: a floor plan from one sentence, as a real DWG/DXF you can open, not an image. Text to CAD, fully local, drawings never upload.
- **View DWG on a Mac** — no DWG viewer on your Mac without a virtual machine? It runs on Mac, Windows, Linux and Android: read, measure and check DWG with no AutoCAD, quantity takeoff, AI drawing review and fake dimension audit included.

## Install: one sentence to your AI

Copy this and paste it into any AI tool — Claude Code, Cursor, Codex, Windsurf, Cline, Trae, Cherry Studio, DeepSeek, whatever you use. It downloads, configures and tests everything itself, then teaches you:

```text
Download https://github.com/daugf2527/maiyulao-cad and set it up in this AI tool as an MCP server or CLI tool. When it is configured, find or generate a sample CAD drawing, test it yourself, then teach me how to use it step by step.
```

Prefer manual install? Windows PowerShell: `irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex`. Linux, macOS, Android Termux: `curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh`. Or grab your platform package from [Releases](https://github.com/daugf2527/maiyulao-cad/releases/latest). Manual MCP setup is one entry: command `maiyulao-cad`, args `mcp`.

## How to use it

Just tell your AI in plain words; it picks the right command. For example:

- "Count all door and window models in this drawing, sum wall lengths per layer, calculate net room areas, export CSV."
- "Check this drawing for faked dimensions and circle them on a copy."
- "Compare the two revisions, list every change, generate a redline PDF."
- "This DWG has 25 sheets in model space — split every frame into searchable PDFs and list drawing numbers and titles."

What it does: open and read DWG/DXF without CAD, automatic quantity takeoff (block counts, line lengths, net areas to CSV/JSON), faked-dimension checks, revision diff with redlines, DWG to searchable vector PDF/SVG/JPG, and AI drawing/editing that always writes a new file and never overwrites your original. GB, ISO, DIN, JIS and KS title blocks, `.shx` rebar fonts and TianZheng entities are supported.

### Four Core API Modules

All four entry surfaces — **CLI** (`maiyulao-cad`), **MCP** (`cad_eval`), **embedded JS/TS** (`cad.*` — 37 exports; call `cad.help()` for a ≤2 KiB 4-module index or `cad.dts()` for full types), and **Python** (`cadpeek` PyO3 thin wrapper) — share one pure-Rust kernel organized around four modules:

| Module | What it covers | CLI | JS/TS (`cad_eval`) |
| --- | --- | --- | --- |
| **1. Viewing & Inspection** | Read structure, title blocks, tables, layers, spatial R-tree query, render JPG/PNG/SVG, local browser WebUI | `inspect`, `query`, `render`, `web` | `cad.open()`, `cad.inspect()`, `cad.query()`, `cad.render()` |
| **2. Drafting & Editing** | Non-destructive draw/edit transactions, history, snaps, 2D constraint solver, parametric IR | `annotate`, `eval` | `cad.Drawing`, `cad.EditTransaction`, `cad.EditHistory`, `cad.snap`, `new cad.Sketch()`, `new cad.ConstructionIR()`, `new cad.Path()`, `cad.create()`, `cad.edit()`, `cad.annotate()` |
| **3. PDF ↔ DWG Round-Trip** | Vector PDF → DWG/DXF (`mode='recover'`, `useSourceIdentity=true` by default; scanned/hybrid pages hand off to VLM); DWG → searchable OCG PDF & split frames | `import-pdf`, `render -o *.pdf` (`--split-frames`) | `cad.importPdf()`, `cad.render()` |
| **4. Quantity Takeoff & QA** | BOM counts, lengths, net areas, formula `.xlsx`, fake-dimension/standards audit, 3-tier revision diff | `measure`, `audit`, `diff` | `cad.measure()`, `cad.audit()`, `cad.diff()`, `cad.exportXlsx()`, `cad.booleanPolygons()`, `cad.offsetPolygon()`, `cad.layoutLabels()`, `cad.place()`, `cad.match()` |

Using the command line yourself? Run `maiyulao-cad --help` (also `doctor`, `mcp`, `eval`, `web`). Python (`pip install maiyulao-cad`), Node.js and Docker are available too.

## Accuracy and limitations

Confirm drawing units and scale before using quantities for construction or procurement, and check degradation warnings when they appear. In validation on 523 historical DXF files, 364 had stable area references and 18 of those comparisons exceeded tolerance — critical quantities still deserve independent review. Very dense drawings can take tens of seconds for full area solving.

## Free version and enterprise support

Starting from `v12.0.0`, Maiyulao CAD is licensed under **`AGPL-3.0-only`** (GNU Affero General Public License v3.0); historical releases `<= v11.7.0` remain under the MIT License. Free to use and modify under `AGPL-3.0-only`. For closed-source commercial integration, private commercial licensing, deployment help, drawing-compatibility adaptation, custom review/takeoff rules, priority fixes or training, please contact us via [GitHub Issues](https://github.com/daugf2527/maiyulao-cad/issues).

## Community

- **QQ group （中文交流群）: 450053762**
- Bugs and feature requests: [GitHub Issues](https://github.com/daugf2527/maiyulao-cad/issues)

If it saved you from installing a multi-gigabyte CAD suite, or helped your AI read its first real DWG drawing, a star helps other engineers find it.

<details>
<summary>Keywords</summary>

AI CAD drawing · DeepSeek CAD · text to CAD · floor plan from one sentence · TianZheng drawing will not open · view DWG without TianZheng · weld map drawing · pressure piping weld map · batch DWG to PDF · view DWG on Mac · read DWG without AutoCAD · quantity takeoff · AI drawing review · fake dimension audit · block counting · pipe length measurement · room area measurement · BOM extraction · drawing revision diff · redline comparison · sheet frame splitting · DWG MCP · CAD MCP · DWG viewer · DWG editor · AutoCAD alternative · local offline · drawings never upload · Maiyulao CAD · 卖鱼佬看图王 · maiyulao-cad · AI画CAD图 · DeepSeek画CAD · 一句话生成户型图 · 不装天正看图 · 天正图纸打不开 · 焊点图怎么画 · DWG批量转PDF · Mac看DWG图纸 · 自动算量 · AI审图 · 查假尺寸 · QQ群450053762

</details>

## Used by

- <a href="https://tzrender.com/"><img src="assets/tzrender.png" width="24" height="24" alt="TZrender" align="absmiddle" /></a> **[TZrender](https://tzrender.com/)**

## Acknowledgments

Thank you to the **1,000+ engineers and developers** who have starred and supported `maiyulao-cad`!

- **[acadrust](https://github.com/hakanaktt/acadrust)** (by [@hakanaktt](https://github.com/hakanaktt) & [@HakanSeven12](https://github.com/HakanSeven12)) — Pure-Rust native DWG/DXF codec powering Maiyulao CAD's read/write pipeline, and **[Open CAD Studio](https://github.com/HakanSeven12/OpenCADStudio)** (by [@HakanSeven12](https://github.com/HakanSeven12)) — Open-source Rust 2D/3D desktop & web CAD application with GPU-accelerated rendering.
- **Contributors**: Deep gratitude to [@tqsJohn](https://github.com/tqsJohn), [@yx-elite](https://github.com/yx-elite), [@wcnzd](https://github.com/wcnzd), [@suwubee](https://github.com/suwubee), [@shanliuling](https://github.com/shanliuling), [@Kaleidoscope-XinFang](https://github.com/Kaleidoscope-XinFang), [@asldja101](https://github.com/asldja101), [@AXBIAO](https://github.com/AXBIAO), [@dhb520cat](https://github.com/dhb520cat), [@xieqing0918](https://github.com/xieqing0918), [@liujiaqi222](https://github.com/liujiaqi222), [@Levier007](https://github.com/Levier007), [@mj8724](https://github.com/mj8724), [@pipiguai87-alt](https://github.com/pipiguai87-alt), and [@kanalia7355](https://github.com/kanalia7355), along with every developer who reported issues, test cases, and sample drawings.
- Thanks also to the [LINUX DO](https://linux.do) community and our QQ group members for continuous feedback and support.

## License

[AGPL-3.0-only](./LICENSE) (GNU Affero General Public License v3.0), effective from `v12.0.0` (historical releases `<= v11.7.0` remain MIT-licensed). For closed-source commercial integration or private commercial licensing, please contact via [GitHub Issues](https://github.com/daugf2527/maiyulao-cad/issues).

## MCP Directories

<p align="center">
  <a href="https://glama.ai/mcp/servers/daugf2527/maiyulao-cad"><img src="https://glama.ai/mcp/servers/daugf2527/maiyulao-cad/badges/score.svg" alt="Glama MCP Server" height="20"></a>
  <a href="https://lobehub.com/mcp/daugf2527-maiyulao-cad"><img src="https://lobehub.com/badge/mcp/daugf2527-maiyulao-cad" alt="LobeHub MCP Badge" height="20"></a>
  <a href="https://grok-build.directory/plugins/maiyulao-cad"><img src="https://img.shields.io/badge/Grok_Build_Directory-Published-blue" alt="Grok Build Directory" height="20"></a>
</p>

<p align="center">
  <a href="https://mcprush.com/to/cad-dwg-dxf-viewer-bom-audit-maiyulao-cad-mcp?ref=badge"><img src="https://mcprush.com/badge/cad-dwg-dxf-viewer-bom-audit-maiyulao-cad-mcp/card.svg" alt="MCPRush" width="380"></a>
</p>


<div align="center">

[![M8ven Score](https://m8ven.ai/badge/mcp/daugf2527/maiyulao-cad)](https://m8ven.ai/mcp/daugf2527/maiyulao-cad?s=readme)
[mcpservers.org](https://mcpservers.org/zh-CN/servers/daugf2527/maiyulao-cad)

</div>


