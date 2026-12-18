<div align="center">

# 🐟 Maiyulao CAD (卖鱼佬看图王)

### Draw, edit, measure and review DWG and DXF files with your AI agent
**No AutoCAD · No ODA · Standalone Rust Binary · Local Offline Runtime · Native Built-in MCP Server**
**免装 AutoCAD / 免 ODA · 一个纯 Rust 单文件 · 原生绘图与编辑 / 算量 BOM / 抓假尺寸审图 / 矢量 PDF / 红线对比**

[![Release](https://img.shields.io/github/v/release/daugf2527/maiyulao-cad?include_prereleases&color=2ea44f)](https://github.com/daugf2527/maiyulao-cad/releases)
[![Downloads](https://img.shields.io/github/downloads/daugf2527/maiyulao-cad/total?color=2ea44f)](https://github.com/daugf2527/maiyulao-cad/releases)
[![Stars](https://img.shields.io/github/stars/daugf2527/maiyulao-cad?style=flat&color=eab308)](https://github.com/daugf2527/maiyulao-cad/stargazers)
[![Forks](https://img.shields.io/github/forks/daugf2527/maiyulao-cad?style=flat&color=0969da)](https://github.com/daugf2527/maiyulao-cad/network/members)
[![CI](https://img.shields.io/github/actions/workflow/status/daugf2527/maiyulao-cad/ci.yml?branch=main&label=CI)](https://github.com/daugf2527/maiyulao-cad/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Pure%20Rust-Zero--Dep-orange)](./rust/cadpeek_rs)
[![MCP Ready](https://img.shields.io/badge/Native%20MCP-Claude%20%7C%20Cursor%20%7C%20Codex%20%7C%20Windsurf-6f42c1)](#-1-click-ai-agent--mcp-setup)
[![Platforms](https://img.shields.io/badge/OS-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-0969da)](#-30-second-installation)

**English** | [简体中文 (完整中文推广版)](./README_ZH.md)

</div>

## What's new in v11.4.0

**Exact curve-containment topology, associative HATCH writeback, scale-adaptive geometry & full 24-bit True-Color extraction.** Plus all `v11.3.1` scratch-drawing (`annotate --create`) and selective quantity-takeoff (`measure --only blocks|lengths`) capabilities:

```sh
maiyulao-cad annotate --create examples/apartment.json -o apartment.dwg --json
maiyulao-cad render apartment.dwg -o plan.jpg --theme dark --max-px 1000
maiyulao-cad measure apartment.dwg --layer AREA --loops --json
```

Change the output suffix to `.dxf` for DXF. MCP exposes `cad_annotate` and Python exposes `create_drawing`. For edits, query a snapshot first and save the result to a new file.

[Floor plan JSON](./examples/apartment.json) · [Detail sheet](./examples/detail-sheet.json) · [Drawing and editing guide](./examples/drawing.md)

![Rendered apartment drawing with a 72 m² exterior outline](./examples/apartment.jpg)


- **Request just the quantities you need.** Use `measure drawing.dwg --only blocks` for block counts or `measure drawing.dwg --layout Model --only lengths` for Model lengths. Both skip area solving.
- **Reuse geometry on repeated requests.** Default Model measurements, loops and audits can share work in one process. To reuse eligible reports across CLI runs, set `CADPEEK_MEASURE_CACHE_DIR` to a private directory. Disk caching is off by default.

[Full changelog](./CHANGELOG.md#1140---2026-12-17) · [Downloads and checksums](https://github.com/daugf2527/maiyulao-cad/releases/latest)

---

> ### 🤖 Zero-Config Setup: Don't Read Docs — Just Copy & Paste This to Your AI!
>
> Works out of the box with **Claude Code / Cursor / Windsurf / Cline / Roo Code / Codex / Trae / Cherry Studio / Antigravity / OpenCode**:
>
> **中文（直接复制发给你的 AI 工具，全自动装好并教你用）：**
> ```text
> https://github.com/daugf2527/maiyulao-cad 帮我下载好，配置到当前 AI 工具内当成 MCP 工具或者 CLI 命令工具；配置完成后，你自己找一份（或生成一份）CAD 图纸文件自己测试一遍，后续要教我怎么使用。
> ```
>
> **English (copy & paste straight into your AI tool):**
> ```text
> Download https://github.com/daugf2527/maiyulao-cad and configure it inside this AI tool as an MCP server or CLI tool. After setup, find (or generate) a sample CAD drawing file to test it yourself, and then teach me how to use it step by step.
> ```

![Maiyulao CAD Public DWG Showcase](./docs/showcase_public.jpg)
<p align="center"><sub><i>100% live renders by <code>maiyulao-cad</code> from permissive open datasets (<code>mlightcad</code> MIT · Autodesk Official Public Samples · WSDOT US Public Domain).</i></sub></p>

---

## 💥 The Problem: Why AI Still Fails on Engineering Drawings

Every team trying to automate **Quantity Takeoff / BOM (算量)**, **Drawing QA Review (审图)**, or **DWG-to-PDF Pipelines** hits three brutal walls:

- **Commercial CAD & SDKs cost $7,000+/yr** and lock you into 4–8 GB Windows desktop installs.
- **Legacy open-source glue (~487 MB `ODAFileConverter` + `Qt` + `ezdxf` + `PyMuPDF`)** crashes on headless Linux without `Xvfb`, garbles CJK `.shx` rebar fonts & legacy codepages, and hangs for minutes on 20 MB+ civil site plans.
- **Feeding screenshots to Vision LLMs (`GPT-4o` / `Claude` / `Qwen-VL`) hallucinates wildly** — independent benchmarks show **< 25% accuracy** on dense floor plans: 100,000+ vectors blur into unreadable pixels, nested `INSERT` block attributes vanish, room areas are guessed, and **manually faked dimensions (`DIMOVERRIDE` — drawn at `1200mm` but typed as `"1500"`) are 100% invisible in an image**.

**Maiyulao CAD (`maiyulao-cad`) fixes the root cause:**
A **standalone Rust binary** reads DWG and DXF files directly. You can inspect the geometry, review measurement evidence and use your AI agent to interpret the results.

---

## ⚡ 4-Way Showdown: Why Maiyulao CAD Wins

| Dimension | Commercial CAD / SDK<br/>(`AutoCAD / RealDWG`) | Legacy Open-Source Glue<br/>(`ODA + Qt + Python`) | Screenshot-to-VLM<br/>(`GPT-4o / Claude / VL`) | 🐟 **Maiyulao CAD**<br/>(`Pure-Rust Single Binary`) |
| :--- | :---: | :---: | :---: | :---: |
| **License & Cost** | 💰 $7,000+ / yr | Free (proprietary ODA bin) | High vision-token cost | ✅ **100% Free MIT Open-Source** |
| **Footprint & Runtime** | 4–8 GB desktop suite | ~487 MB (Qt + Xvfb + Python) | Cannot open `.dwg` | ✅ **<= 23 MiB single CLI file (`libc/libm` only)** |
| **Takeoff & Area Accuracy** | Exact (manual or custom C++) | Arcs/splines often flattened | ❌ **Guesses areas & misses blocks** | ✅ **Curve measurements with source and precision details** |
| **Catch Faked Dimensions** | Manual property inspection | No built-in check | ❌ **Completely blind** | ✅ **Instant `audit` catches tampered dims** |
| **Dirty & Multilingual DWGs** | Native (needs vertical plugins) | Frequent SHX / GBK mojibake | ❌ Tiny text blurs into noise | ✅ **Auto `.shx` rebar, `TArch`, 5-lang title blocks** |
| **Latency & Complex Plans** | Slow GUI startup | Hangs > 4 minutes | Unreadable after downscaling | ✅ **`~0.21 s` median (`query` / DXF `measure`); `10–35 s` on 1,000+ loop plans** |
| **Data Security & Privacy** | Local | Local | ❌ **Uploads IP to cloud APIs** | ✅ **Offline Runtime + Path Sandbox (npm fetches release binary once on install)** |
| **Cross-Platform / Headless** | Windows / macOS GUI | Painful on headless Linux | Cloud-dependent | ✅ **Win / Mac / Headless Linux / Docker / Android** |
| **AI Agent Experience** | Fragile Windows COM | Custom Python glue needed | Pixel-only guessing | ✅ **Built-in Pure-Rust MCP + 7 Core Verbs** |

---

## 🌟 8 Killer Capabilities & Highlights

### 1️⃣ BOM Takeoff and Closed-Loop Net Area
- **Deep Nested Block & Pipe Length Takeoff**: Recursively expands nested `INSERT`s, `MINSERT` arrays, and XREFs to count equipment/doors/valves and measure layer lengths — exporting **Excel-ready UTF-8-SIG CSVs** directly from Model or layout geometry.
- **"Count by Example" for Exploded Symbols (`--like-bbox`)**: Even when anti-copy scripts explode blocks into raw `LINE`/`ARC` strokes, point at one sample box and `query --like-bbox` counts every matching symbol across the sheet (**rotation-, mirror-, and scale-invariant**)!
- **Curved areas and gap repair**. Measure arcs, ellipses and splines, inspect hole deductions and select a gap tolerance in drawing units with `measure --loops --gap-tol`.
- **Never Invents Fake Square Meters**: Separates **dimension-verified physical `total_net_area_m2`** from **header-declared `header_insunits_area_m2`**, and automatically splits multi-scale ModelSpace drawings (`1:1` plan + `10×` detail) into independent `scale_zones`.

![BOM Takeoff, XREF Expansion & HD Region Cropping Showcase](./docs/screenshots/takeoff_area_showcase.jpg)

### 2️⃣ Tamper-Proof Engineering QA Audit + AEC & MCAD Domain Packs
- **Instant Fake-Dimension Catcher**: Compares every `DIMENSION`'s true geometric anchor distance against its displayed override text — catching "drawn `1200`, typed `1500`" tampering in one command.
- **Pluggable Vertical Intelligence**:
  - **AEC Building Mode (`--domain aec --with-axes`)**: Extracts structural axis grids, cross-checks door/window schedules against floor-plan counts, and decodes TianZheng (`TArch`) walls/openings/columns even when `PROXYGRAPHICS=0`.
  - **MCAD Manufacturing Mode (`--domain mcad`)**: Parses GD&T Feature Control Frames (`TOLERANCE`), surface roughness callouts, and `ISO 286` (`H7/g6`) shaft/hole fit tolerances.

![Catching Faked Dimensions & Native DWG Redline Write-Back](./docs/screenshots/audit_tamper_showcase.jpg)

### 3️⃣ Auto-Aligned Revision Diff + CAD Revision-Cloud Redlines
- Received a revised `.dwg` with zero changelog? `diff` runs a 3-tier spatial & semantic diff (with `--auto-align` RANSAC registration if the drawing shifted and translation-invariant `--tol`), listing every added/deleted/modified item and drawing **wavy CAD revision clouds (`DIFF_REVCLOUD`) onto a redline vector PDF or high-res JPG**.

![Auto-Aligned Revision Diff & Wavy Revision-Cloud Redlines](./docs/screenshots/diff_redline_showcase.jpg)

### 4️⃣ Crisp Headless Viewing, Multi-Frame Sheet Splitting & Searchable CJK Vector PDF
- **1-Command Multi-Frame Sheet Splitter (`--split-frames`)**: Automatically detects 20–50 sub-frames packed inside one ModelSpace `.dwg` and splits them into individual JPGs or multi-page vector PDFs.
- **Publication-Grade Fidelity**: Honors `.ctb / .stb` plot styles, PaperSpace multi-`VIEWPORT` polygonal clipping, true vector `HATCH` patterns (`ANSI31`, `AR-CONC`, gravel, sand), merged `ACAD_TABLE`s + `FIELD` formulas, and auto-straightens rotated `$UCSXDIR` sheets.
- **Ctrl+F Searchable Vector PDF & Layered SVG**: Pure-Rust CJK font auto-discovery and glyph subsetting (`ToUnicode` CMap) produce razor-sharp vector PDFs whose text is selectable, copyable, and RAG-indexable.

### 5️⃣ Non-Destructive AI Markup Write-Back to Native `.dwg` & `.dxf`
- `annotate` draws AI review callouts, leaders, and revision clouds onto a dedicated `AI_REVIEW_NOTES` layer in a **new `.dwg` or `.dxf` copy** (strictly refusing to overwrite the original), ready for engineers to open directly in AutoCAD.

### 6️⃣ Civil Site Plans to Interactive Satellite Web Maps (GIS Slippy Tiles)
- Turn 20 MB+ highway, utility, or hydropower site plans into Leaflet slippy-tile pyramids + GeoJSON (`render --tiles --gcp`), overlaid onto OpenStreetMap or satellite imagery in seconds.

### 7️⃣ Multi-Core Folder Cataloging & Instant Cross-Drawing Search
- Index hundreds of project `.dwg` files in parallel (`inspect ./drawings -o ./catalog`) and run instant regex queries across the entire project binder (`query ./catalog --text "C30|DN150|FIRE PUMP" --regex`).

### 8️⃣ Battle-Tested on Real "Dirty" Global & Chinese Drawings
- **Zero-Config `.shx` Rebar Recognition**: Auto-discovers `.shx` fonts in the drawing's folder and identifies Grade I–IV rebar symbols `Φ(Ⅰ–Ⅳ)` by **glyph stroke topology** (never misclassifying standard BigFonts).
- **5-Standard Title Blocks + Borderless 3-Line Schedules**: 4-corner topological PSLG extraction handles **Chinese (GB), English (ANSI/ISO), German (DIN), Japanese (JIS), and Korean (KS)** title blocks, R2018+ multiline `ATTRIB`s, and borderless 3-line open tables (`三线表`).
- **What You See Is What AI Reads**: Automatically suppresses obsolete text/geometry hidden beneath higher-draw-order `WIPEOUT` masks (retrievable via `--include-occluded` for forensics) and isolates unknown custom ObjectARX classes without crashing.

---

## 💬 Real Prompts You Can Ask Your AI Immediately After Setup

Once connected via MCP in Claude Code, Cursor, or Windsurf, just talk to your drawings naturally:

- 📐 **BOM & Room Area Takeoff**: *"Read `./floor1_plan.dwg`, count all door/window models, sum wall lengths per layer, calculate net floor areas for all closed rooms, and export CSV tables."*
- 🕵️ **Catch Tampered Dimensions**: *"Audit `./steel_joint.dwg` for any manually overridden fake dimensions or broken leader bindings, and write redline review clouds to `reviewed_joint.dwg`."*
- 🔄 **Compare Two Revisions**: *"Compare `./rev_A.dwg` and `./rev_B.dwg`, summarize every changed pipe, block, and note, and generate `changes_redline.pdf`."*
- 🗂️ **Split Multi-Frame DWG to PDFs**: *"This `./hvac_all_sheets.dwg` has 25 sheets inside ModelSpace. Split every frame into searchable vector PDFs and list each sheet's drawing number and title."*
- ⚙️ **Manufacturing Inspection Prep**: *"Run MCAD audit on `./spindle_housing.dwg` and extract the title block, technical notes, dimensional tolerances, GD&T frames, and ISO fits into an inspection checklist."*

---

## 🧩 Clean Architecture: 7 Orthogonal AI Agent Primitives

Instead of drowning LLMs in 40 brittle micro-tools, everything composes cleanly from **7 orthogonal verbs** shared identically across CLI and MCP:

```mermaid
flowchart LR
  DWG["📄 Any .dwg / .dxf<br/>or Project Folder"] --> INS["1. inspect<br/>Spatial TOC / Title Block / Tables / Frames"]
  INS --> QRY["2. query<br/>Regex Search / Spatial Filter / Symbol Match"]
  INS --> MEA["3. measure<br/>BOM Counts / Lengths / Closed-Loop Net Area"]
  INS --> AUD["5. audit<br/>Fake-Dim Check / AEC Axes / MCAD GD&T"]
  DWG --> DIF["6. diff<br/>Auto-Aligned Diff + Redline Clouds"]
  QRY & MEA & AUD --> REN["4. render<br/>HD Crop / Searchable PDF / SVG / GIS Tiles"]
  AUD & DIF --> ANN["7. annotate<br/>Create, edit and annotate DWG / DXF"]
```

---

## 🚀 30-Second Installation

### Option 1: Standalone Single Binary (Recommended — Zero Python / Zero Node)

**Linux, macOS & Android (Termux):**
```bash
curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
```

**China mirror (fast download):**
```bash
curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | GH_PROXY=https://gh-proxy.com sh
```

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
```

**[Download v11.4.0](https://github.com/daugf2527/maiyulao-cad/releases/tag/v11.4.0)**

[Windows x64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-windows-x86_64.zip) · [Windows 7 SP1 x64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-windows-x86_64-win7.zip) · [macOS Apple Silicon](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-darwin-arm64.tar.gz) · [macOS Intel](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-darwin-x86_64.tar.gz) · [Linux x64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-linux-x86_64.tar.gz) · [Linux ARM64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-linux-aarch64.tar.gz) · [Android ARM64](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-v11.4.0-android-aarch64.tar.gz)

[Linux x64 MCPB](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/maiyulao-cad-11.4.0.mcpb) · [SHA-256](https://github.com/daugf2527/maiyulao-cad/releases/download/v11.4.0/SHA256SUMS.txt)

### Option 2: `npx` / `pip` / `cargo` / `Docker`

```bash
# Node.js (postinstall downloads & SHA-256-verifies the GitHub Release binary;
# for air-gapped hosts, pre-set MAIYULAO_CAD_BINARY_PATH=/path/to/maiyulao-cad or MAIYULAO_CAD_SKIP_DOWNLOAD=1)
npx github:daugf2527/maiyulao-cad doctor
npm install -g github:daugf2527/maiyulao-cad

# Python (prebuilt Pure-Rust PyO3 wheels, <=200 LoC shim, 100% offline runtime)
python -m pip install -U maiyulao-cad

# Rust Cargo
cargo install --git https://github.com/daugf2527/maiyulao-cad --no-default-features --features cli --bin maiyulao-cad

# Docker (~195 MB uncompressed: debian:bookworm-slim + ~91 MB fonts-noto-cjk + <= 23 MiB CLI; zero ODA / zero Xvfb)
docker build -t maiyulao-cad .
docker run --rm -v "$PWD:/work" maiyulao-cad inspect /work/drawing.dwg --json
```

---

## 🔌 1-Click AI Agent & MCP Setup

### Claude Code Marketplace Plugin (bundles CAD reading `SKILL.md` + native MCP)
```bash
claude plugin marketplace add daugf2527/maiyulao-cad
claude plugin install maiyulao-cad@maiyulao-cad
```

### Universal MCP Config (`Cursor`, `Windsurf`, `Claude Desktop`, `Codex`, `Cline`, `Cherry Studio`)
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
> Exposes the 7 lean core tools by default (`--profile core`). Pass `["mcp", "--profile", "aec"]`, `"mcad"`, or `"full"` to unlock vertical domain toolsets.

---

## 🛠️ CLI & SDK Cheat Sheet

### CLI Quick Reference
```bash
# 0. Self-check engine & inspect machine-readable CLI schema
maiyulao-cad doctor --json
maiyulao-cad schema --json

# 1. INSPECT — Spatial TOC (title block, notes, tables, layers) + preview with coordinate grid
maiyulao-cad inspect drawing.dwg --preview overview.jpg --grid --max-kb 98 --json

# 2. QUERY — Regex search, block instances, or exploded-symbol matching (--like-bbox)
maiyulao-cad query drawing.dwg --text "C30|DN100|Φ\(Ⅲ\)" --regex --json
maiyulao-cad query drawing.dwg --instances --block "DOOR*" --json
maiyulao-cad query drawing.dwg --like-bbox 100,200,150,250 --json

# 3. MEASURE — BOM CSV export & closed-room net area with 1.0 drawing unit gap closure
maiyulao-cad measure drawing.dwg --only blocks --json
maiyulao-cad measure drawing.dwg --layout Model --only lengths --json
maiyulao-cad measure drawing.dwg --csv-dir ./bom_csv --json
maiyulao-cad measure drawing.dwg --loops --min-area 1.0 --gap-tol 1.0 --json

# 4. RENDER — High-res crop, searchable vector PDF, layered SVG, multi-frame split, GIS tiles
maiyulao-cad render drawing.dwg -o detail.jpg --norm 0.2,0.1,0.6,0.5 --theme light --ctb plot.ctb --json
maiyulao-cad render drawing.dwg -o out.pdf --layout all --json
maiyulao-cad render drawing.dwg -o out.svg --json
maiyulao-cad render drawing.dwg -o ./sheets --split-frames --json
maiyulao-cad render site_plan.dwg -o ./tiles --tiles --min-zoom 0 --max-zoom 4 --json

# 5. AUDIT — Fake-dimension check + optional AEC / MCAD domain packs
maiyulao-cad audit drawing.dwg --domain aec --with-axes --json

# 6. DIFF — RANSAC auto-aligned revision diff with wavy redline PDF
maiyulao-cad diff v1.dwg v2.dwg --tol 0.5 --auto-align -o redline.pdf --json

# Create a new editable drawing from the sample JSON
maiyulao-cad annotate --create examples/apartment.json -o apartment.dwg --json
maiyulao-cad measure apartment.dwg --layer AREA --loops --json

# 7. ANNOTATE — Write AI review clouds & callouts to a new .dwg / .dxf
maiyulao-cad annotate drawing.dwg -o reviewed.dwg --note "1200,850,Verify beam depth" --include-audit --json
```

The [detail sheet](examples/detail-sheet.json) shows solid hatching with a hole, a spline, an ellipse, multiline text, a dimension style and a paper viewport. Use `--edit` to move, copy, rotate, uniformly scale or delete independent Model entities.

To move an existing block reference, get its handle and snapshot with `query --instances --layout Model --no-rotate`, then run `annotate apartment.dwg --edit moves.json -o moved.dwg --json`. Only the selected placements move. Wall openings and dimensions stay in place. The [drawing guide](examples/drawing.md) shows how to build the request for CLI, MCP and Python.

### Repeated measurements

Use `--only blocks` for grouped block counts or `--layout Model --only lengths` for model lengths. Both skip the area solver. MCP accepts the same `only` values. In a persistent process, a full default Model measurement supplies loops and layer areas for subsequent requests, including changes of unit or scale. Layers, windows, gap repair and nondefault visibility are computed separately.

For reuse across CLI processes, set `export CADPEEK_MEASURE_CACHE_DIR="$HOME/.cache/maiyulao-cad"`. Use a private directory because entries contain the original JSON. Single-layout summaries and loop reports are keyed by arguments, build, settings, drawing and XREF snapshot. The cache holds up to 32 entries of up to 4 MiB each. Degraded results, CSV exports and context writes bypass reuse. Unset the variable to disable it or delete the `measure-v1` subdirectory to clear it.

### Python SDK (Thin PyO3 Binding)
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

### Node.js Wrapper
```js
const cad = require("maiyulao-cad");

const info = cad.inspect("drawing.dwg");
console.log(info.inspect.ok, info.inspect.active_layout, info.inspect.title_block);

const renderMeta = JSON.parse(cad.run(["render", "drawing.dwg", "-o", "out.pdf", "--layout", "all", "--json"]));
const takeoff = JSON.parse(cad.run(["measure", "drawing.dwg", "--json"]));
```

---

## Measurement checks and limits

Before release, we compared two consecutive geometry revisions on 15 public DWGs. The 45 output pairs from `measure`, `measure --loops` and `audit` were byte-identical. These commands share geometry code, so this comparison checks for regressions.

Of 523 historical DXFs, 364 had stable independent area references. In that subset, 300 nonzero comparisons were within tolerance, 46 pairs were both zero, and **18 exceeded tolerance**. The other 159 lacked stable references. For critical quantities, check units, source boundaries and degradation warnings. Output rounding in `net_area_error` covers only the last rounding step. Overall geometric error still needs independent review.

[Evidence and open issues](./docs/scene_ir_worklist.md) · [Review method](./docs/layer_review.md)

### Reproducible performance, offline & container notes

- **Latency & memory scaling**: Across 2,242 evaluated corpus paths (1 thread/process), `inspect` and `query` run at a `~0.21 s` median (`measure --only lengths` `~0.51 s` median; 523-file DXF `measure` `0.21–0.25 s` median). On dense production drawings with thousands of intersecting closed loops (such as `canteen.dwg` with 17,650+ loops), full planar polygonization and Even-Odd boolean area solving take `10–35 s` and `~340–400 MiB` peak RSS per process. Skip area solving with `--only blocks` / `--only lengths` when areas are not needed, and cap batch memory or block expansion with `CADPEEK_WORKING_SET_MB` and `MAIYULAO_CAD_MAX_EXPANDED`. Reproducible benchmark entrypoints: [`scripts/eval/action_sweep.py`](./scripts/eval/action_sweep.py), [`scripts/eval/scale_baseline.py`](./scripts/eval/scale_baseline.py), [`scripts/eval/curve_regression.py`](./scripts/eval/curve_regression.py), and [`scripts/run_public_dwg_suite.py`](./scripts/run_public_dwg_suite.py).
- **Offline vs. install-time downloads**: Both the standalone Rust CLI binary (`<= 23 MiB` release gate) and prebuilt Python PyO3 wheels run **100% offline at runtime** with zero cloud calls or external CAD converters. By contrast, `npm install` runs `npm/scripts/postinstall.js` once to fetch and SHA-256-verify the matching platform binary from GitHub Releases; in air-gapped environments, pre-provision the binary and set `MAIYULAO_CAD_BINARY_PATH=/path/to/maiyulao-cad` (or `MAIYULAO_CAD_SKIP_DOWNLOAD=1`).
- **Docker image size**: Building [`Dockerfile`](./Dockerfile) produces a `~190–210 MB` uncompressed image (`debian:bookworm-slim` `~75 MB` + `fonts-noto-cjk` `~91 MB` for CJK vector PDF/raster text + `<= 23 MiB` stripped `maiyulao-cad` binary). Omitting `fonts-noto-cjk` reduces the runtime image to `~100 MB` on ASCII-only workloads.

---

## Next steps

We are checking multiple intersections and near-tangent curves, extending library polygonization while retaining source edges, and measuring total area error for mixed curved boundaries.

---

## ⭐ Star & Share

If **Maiyulao CAD** saved you from installing a 5 GB CAD suite or helped your AI Agent read its first real `.dwg` blueprint without hallucinating, please drop a **Star ⭐** on GitHub and share it with your fellow engineers & AI builders!

- **License**: [MIT License](./LICENSE) (free for commercial & private on-prem use)
- **Release History**: [CHANGELOG.md](./CHANGELOG.md)
- **Community / QQ Group (中文交流群)**: `450053762`

<!-- mcp-name: io.github.daugf2527/maiyulao-cad -->

## Acknowledgements

Thanks to the [LINUX DO](https://linux.do) community for feedback and support.

