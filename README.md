<div align="center">

# 🐟 Maiyulao CAD (卖鱼佬看图王)

**Zero-AutoCAD · Zero-ODA · Pure-Rust CAD (`.dwg` / `.dxf`) Engine & MCP Server for AI Agents**
**纯 Rust 免 AutoCAD / 免 ODA 看图、算量 BOM、审图、导出矢量 PDF/SVG、版本红线对比与 GIS 瓦片引擎**

[![Release](https://img.shields.io/github/v/release/daugf2527/maiyulao-cad?include_prereleases&color=2ea44f)](https://github.com/daugf2527/maiyulao-cad/releases)
[![Downloads](https://img.shields.io/github/downloads/daugf2527/maiyulao-cad/total?color=2ea44f)](https://github.com/daugf2527/maiyulao-cad/releases)
[![Stars](https://img.shields.io/github/stars/daugf2527/maiyulao-cad?style=flat&color=eab308)](https://github.com/daugf2527/maiyulao-cad/stargazers)
[![Forks](https://img.shields.io/github/forks/daugf2527/maiyulao-cad?style=flat&color=0969da)](https://github.com/daugf2527/maiyulao-cad/network/members)
[![CI](https://img.shields.io/github/actions/workflow/status/daugf2527/maiyulao-cad/ci.yml?label=CI)](https://github.com/daugf2527/maiyulao-cad/actions)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](./LICENSE)
[![Rust](https://img.shields.io/badge/Core-Pure%20Rust%20~19MB-orange)](./rust/cadpeek_rs)
[![MCP Ready](https://img.shields.io/badge/MCP-Claude%20%7C%20Cursor%20%7C%20Codex%20%7C%20Windsurf-6f42c1)](#claude-code-plugin-claude-plugin--native-pure-rust-mcp)
[![Platforms](https://img.shields.io/badge/OS-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-0969da)](#-installation)

**English** | [简体中文](./README_ZH.md)

</div>

---

> ### 🤖 不会配置？直接复制下面这句话发给你的 AI 工具！（Don't want to configure manually? Just copy & paste this to your AI!）
>
> 支持 **Claude Code / Cursor / Codex / Windsurf / Cline / Roo Code / Trae / OpenCode / Antigravity / Cherry Studio** 等任意支持终端或 MCP 的 AI 工具：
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

## 🔥 Why Maiyulao CAD? (Stop Paying $7,000/yr or Letting LLMs Hallucinate Blueprints)

Trying to make AI read real AutoCAD `.dwg` drawings for **BOM / Quantity Takeoff (算量)**, **Drawing Review (审图)**, or **PDF Conversion** usually hits three walls:
1. **Commercial DWG SDKs cost $7,000+/yr** and lock you into heavy Windows/C++ runtimes.
2. **Legacy open-source stacks (~487 MB ODA + Qt + ezdxf + PyMuPDF)** fail silently on modern DWG versions, output blank drawings, garble Chinese SHX/GBK text, or hang for minutes on 20 MB+ site plans.
3. **Pure-vision VLM screenshots hallucinate numbers** — they guess room areas, misread tiny text, miss nested `INSERT`/`MINSERT` blocks, and cannot verify tampered dimensions.

**Maiyulao CAD (卖鱼佬看图王, `maiyulao-cad`)** gives your AI Agent a **deterministic, zero-hallucination CAD "Eyes + Caliper + Calculator"** in a **~19 MB standalone Pure-Rust binary** (`libc`/`libm` only) — reading binary `.dwg` (R12–R2018+ / AC1009–AC1032) and `.dxf` directly with **no AutoCAD, no ODA File Converter, no Xvfb, and no Python/Qt bloat**.

**Built for:** Architecture / Structural / MEP / Low-Voltage (弱电) / Civil / Hydropower / Mechanical CAD Review · AI BOM & Quantity Takeoff (自动算量 / 工程量清单) · Closed-Room Net Area Calculation (`loops`) · Multi-Frame Auto-Splitting (`frames`) · Revision Cloud Redline Diff (`diff`) · Headless DWG-to-Searchable-PDF/SVG · Engineering Site Plan GIS Tile Pyramids (`tile` + OSM / Gaode Satellite). See [CHANGELOG.md](./CHANGELOG.md) for release history.

![Maiyulao CAD Public DWG Showcase](./docs/showcase_public.jpg)

---

## ✨ Key Capabilities

- **v10.0.0 Unified Core, 7 Orthogonal Primitives & Zero-Guessing Spatial TOC**:
  - Single-source-of-truth **Scene-IR / `RichSceneIR`** drives all inspection, geometry queries, area loops, raster/PDF/SVG rendering, and GIS tiles — deleting 10,950+ LOC of legacy Python wrappers and unifying cross-pipeline `bbox` & closed-loop `area_m2` conservation.
  - **7 Orthogonal CLI & Default MCP Verbs** (`inspect`, `query`, `measure`, `render`, `audit`, `diff`, `annotate`) with backward-compatible hidden aliases, dynamic MCP `protocolVersion` negotiation, `cad_measure(..., offset=...)` cursor pagination, and zero-domain **`callout_clusters`**.
  - **Context-Safe Spatial TOC & Lossless Pagination**: Default `inspect` acts as a compact spatial table of contents (`title_block` deterministic cell extraction with zero suffix guessing, geometric lexicon-free `design_notes`, frame sub-view decoupling, `DIMENSION` anchor `defpoint1`/`defpoint2` + `bound_targets`), while `--full` streams untruncated offline ingestion and `query --type ANY_TEXT --offset` shares deterministic `(y desc, x asc)` spatial sorting with `inspect.texts`.
  - **Containment-Safe Region Takeoff & Pluggable Domain Packs**: `--bbox` local area extraction (`measure` / `loops` / `audit`) enforces strict polygon containment so outer borders never leak into sub-regions, `query --text` composes seamlessly with `--bbox`/`--norm`/`--layer`/`--type`, plus `query --like-bbox` exploded-symbol matching, RANSAC `diff --auto-align`, `render --tiles --gcp` satellite overlay + GeoJSON, native binary `.dwg` output, and opt-in `--profile aec` / `--profile mcad` domain packs.
- **~19 MB Standalone Native Binary (`libc` + `libm` only)**: Replaces the ~487 MB legacy stack (`ODAFileConverter` + `Qt` + `ezdxf` + `PyMuPDF` + `Shapely` + `NumPy`), running **5×–25× faster** with zero crash/timeout hangs on 20 MB+ topographic site plans.
- **High-Fidelity Headless 2D Raster & Vector PDF Rendering**:
  - Native binary DWG/DXF decoding via `acadrust`, rasterization via `tiny-skia` + `fontdue`, and searchable vector PDF with automatic CJK font subsetting (`ToUnicode` CMap) via `krilla`.
  - Native PaperSpace multi-`VIEWPORT` clipping, `.ctb` plot-style color/lineweight overrides, dashed/dotted/center/phantom linetypes, true vector `HATCH` patterns (`ANSI31–38`, `AR-CONC`, `AR-SAND`, `GRAVEL`, `EARTH`, etc.) + solid/gradient true colors, merged `ACAD_TABLE` cells with `FIELD` formula recovery, `MULTILEADER` arrows, `Wipeout`, `XClip`, mirrored OCS (`Z = -1`), and `$UCSXDIR` auto-straightening.
  - Deep CJK / Chinese engineering support: `\M+5` GBK, `\U+` Unicode, rebar symbols `%%130–134`, `%%u`/`\L` underlines, inline MTEXT `\C` color overrides, and vertical single-character label stitching.
- **Structured Extraction, Engineering Audit & Revision Diff**:
  - `inspect` / `search`: Extract texts, dimensions, `ACAD_TABLE` (incl. `FIELD` formulas), wireframe grid tables, layers, layouts, and XREFs as clean JSON for LLMs.
  - `frames`: Automatic multi-frame sheet detection and batch JPEG / multi-page PDF splitting.
  - `audit`: Dimension override/tampering detection, `rstar` R*-tree leader-to-geometry binding, and `i_overlay` planar polygon stitching with area verification (no 8,000-segment limit).
  - `stats`: Per-block and per-layer length & closed-area takeoff with UTF-8-SIG CSV export.
  - `diff`: Three-tier geometric & semantic revision comparison with wavy CAD revision-cloud redline JPEG / vector PDF (`DIFF_REVCLOUD`).
- **AI Agent Ready**: Native pure-Rust **MCP Server** (`maiyulao-cad mcp` via `stdio`) with zero Python or Node runtime required.

---

## 🚀 Installation

### 1. Standalone Binary (Recommended — Zero Python / Zero Node)

**Linux, macOS & Android (Termux):**
```bash
curl -fsSL https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
```

**China mirror (fast download):**
```bash
GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
```

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
```

**Prebuilt archives (4 OS / 6 targets, built-in native CJK font auto-detection on Windows / macOS / Linux / Android):**
Download directly from [GitHub Releases](https://github.com/daugf2527/maiyulao-cad/releases):
- **Windows**: `windows-x86_64.zip` (auto-detects Microsoft YaHei / SimHei)
- **macOS**: `darwin-arm64.tar.gz` (Apple Silicon) & `darwin-x86_64.tar.gz` (Intel, auto-detects PingFang / STHeiti)
- **Linux**: `linux-x86_64.tar.gz` & `linux-aarch64.tar.gz` (auto-detects Noto CJK / WQY)
- **Android**: `android-aarch64.tar.gz` (runs natively in Termux, Waydroid, `adb shell`, or embedded in Android apps; auto-detects `/system/fonts/NotoSansCJK-Regular.ttc`)

### 2. Node.js (`npm` / `npx`)

```bash
# Run immediately via GitHub (works right now)
npx github:daugf2527/maiyulao-cad doctor

# Or install globally once published on npm
npm install -g maiyulao-cad
maiyulao-cad inspect drawing.dwg --json
```

### 3. Python (`pip` — CLI + Thin PyO3 SDK)

```bash
# Install directly from GitHub (thin PyO3 JSON wrapper over pure-Rust _rust_core, zero heavy legacy deps)
pip install "git+https://github.com/daugf2527/maiyulao-cad.git"

# Or install from PyPI once published (with dev/fixture test extras via maiyulao-cad[dev])
pip install maiyulao-cad
```

### 4. Rust (`cargo`)

```bash
cargo install --git https://github.com/daugf2527/maiyulao-cad --no-default-features --features cli --bin maiyulao-cad
```

### 5. Docker (Zero ODA / Zero Xvfb, ~80 MB Pure-Rust Image)

```bash
docker build -t maiyulao-cad .
docker run --rm -v "$PWD:/work" maiyulao-cad inspect /work/drawing.dwg --json
docker run --rm -i -v "$PWD:/work" maiyulao-cad mcp
```

### 6. Build from Source

```bash
git clone https://github.com/daugf2527/maiyulao-cad.git
cd maiyulao-cad/rust/cadpeek_rs
cargo build --release --no-default-features --features cli --bin maiyulao-cad
./target/release/maiyulao-cad doctor
```

---

## 🛠️ Quick Start

### Command-Line Interface

```bash
# 1. Self-check engine & system CJK fonts
maiyulao-cad doctor

# 2. Inspect structure, texts, tables, dimensions & render preview JPG with coordinate grid
maiyulao-cad inspect drawing.dwg --preview preview.jpg --grid --json

# 3. Search keywords / regex with spatial & layer filters, and lossless ANY_TEXT pagination
maiyulao-cad query drawing.dwg --text "C30|Φ\(Ⅲ\)" --layer BEAM --bbox 0,0,5000,3000 --json
maiyulao-cad query drawing.dwg --type ANY_TEXT --offset 0 --limit 200 --json

# 4. High-res crop (world bbox or [0..1] normalized region, light/dark/bw themes, .ctb support)
maiyulao-cad crop drawing.dwg -o full.jpg --max-px 1600 --theme light
maiyulao-cad crop drawing.dwg --norm 0.2,0.1,0.6,0.5 --grid -o detail.jpg

# 5. Export searchable vector PDF (single layout or all layouts multi-page)
maiyulao-cad pdf drawing.dwg -o out.pdf --layout all

# 6. Auto-detect multi-frame sheets and split into individual images / PDF pages
maiyulao-cad frames drawing.dwg --export-dir ./sheets --pdf sheets.pdf

# 7. Engineering audit (dimension overrides, leader bindings, stitched closed areas)
maiyulao-cad audit drawing.dwg --json

# 8. Quantity takeoff (block & layer lengths/areas) to UTF-8-SIG CSV
maiyulao-cad stats drawing.dwg --csv-dir ./csv --json

# 9. Revision diff with CAD revision-cloud redline PDF & JPEG
maiyulao-cad diff v1.dwg v2.dwg --pdf redline.pdf --jpg redline.jpg

# 10. Slippy / Deep-Zoom tile pyramid + Leaflet map viewer (AcDbGeoData & R*-Tree)
maiyulao-cad tile drawing.dwg -o ./tiles --min-zoom 0 --max-zoom 4 --format png

# 11. Detect multi-frame sheets & split into per-sheet JPG / PDF files
maiyulao-cad frames drawing.dwg --json
maiyulao-cad crop drawing.dwg --split-frames -o ./split_jpgs
maiyulao-cad pdf drawing.dwg --split-frames -o ./split_pdfs

# 12. Parallel batch catalog & instant cross-drawing search
maiyulao-cad batch ./drawings -o ./catalog --recursive
maiyulao-cad catalog-search ./catalog "C30" --json

# 13. Agent-native machine schema introspection & standard Agent Skill
maiyulao-cad schema
maiyulao-cad schema crop
# See skills/maiyulao-cad/SKILL.md for the Agent-first CAD blueprint reading SOP.

# 14. Grounded labels, vector SVG, deterministic hygiene findings & non-destructive DWG/DXF annotator
maiyulao-cad render drawing.dwg -o crop.jpg --labels-json labels.json --json  # Grounded pixel/norm label boxes
maiyulao-cad render drawing.dwg -o drawing.svg --json                      # Layer-grouped vector SVG
maiyulao-cad audit drawing.dwg --json                                      # Embedded health status & structured engineering findings
maiyulao-cad annotate drawing.dwg -o reviewed.dxf --note "100,200,Check clearance" --include-audit --json  # UTF-8 PaperSpace-safe

# 15. v10.0.0 7 Orthogonal Core Primitives, Exploded-Symbol Takeoff, Domain Packs & Pure-Rust MCP
maiyulao-cad mcp                                                        # Default 7-tool pure-Rust stdio MCP (--profile core|aec|mcad|full)
maiyulao-cad query drawing.dwg --like-bbox 100,200,150,250 --json       # Exploded-symbol template matching (rotation/mirror/scale-invariant)
maiyulao-cad measure drawing.dwg --loops --min-area 1.0 --json          # BOM + containment-safe closed-room net area_m2 & contained texts
maiyulao-cad measure drawing.dwg --instances --offset 0 --limit 100 --json  # Paginated INSERT/MINSERT block instances & ATTRIBs
maiyulao-cad render drawing.dwg -o out.pdf --json                       # Auto-routed JPG/OCG-PDF/SVG/tiles/GeoJSON/DWG-split
maiyulao-cad audit drawing.dwg --domain aec --with-axes --json          # Pluggable AEC (AxisGrid/schedules/TArch) or --domain mcad (GD&T/ISO 286)
maiyulao-cad diff old.dwg new.dwg --auto-align -o redline.pdf --json    # RANSAC auto-aligned diff + redline PDF
maiyulao-cad annotate drawing.dwg -o reviewed.dwg --note "100,200,Check" --json  # Native binary .dwg / .dxf markup write-back
```

### Claude Code Plugin (`.claude-plugin`) & Native Pure-Rust MCP

Install directly as a Claude Code plugin (bundles `skills/maiyulao-cad` + native `maiyulao-cad mcp`):
```bash
claude plugin marketplace add daugf2527/maiyulao-cad
claude plugin install maiyulao-cad@maiyulao-cad
```

Or register the zero-Python native `stdio` MCP server (7 orthogonal core tools by default; pass `--profile aec`, `mcad`, or `full` to add domain/legacy tools) in any MCP client:
```json
{
  "mcpServers": {
    "maiyulao-cad": { "command": "maiyulao-cad", "args": ["mcp"] }
  }
}
```

### Python SDK (Thin PyO3 JSON Wrapper)

```python
from cadpeek import (
    inspect_cad, query_entities, block_instances, extract_loops,
    stats_drawing, crop_cad, export_pdf, export_svg,
    audit_drawing, diff_drawings, annotate_drawing,
)

info = inspect_cad("drawing.dwg")
print(info["active_layout"], info["layouts"], info["text_count"])

entities = query_entities("drawing.dwg", layers=["WALL"], offset=0, limit=200)
blocks = block_instances("drawing.dwg", offset=0, limit=100)
loops = extract_loops("drawing.dwg", min_area=1.0)
export_pdf("drawing.dwg", "output.pdf", layout="all")
audit = audit_drawing("drawing.dwg")
```

Start the native pure-Rust MCP server for Claude / Cursor / Codex / AI agents:
```bash
maiyulao-cad mcp
# Optional domain/legacy profiles: core (default 7 tools) | aec | mcad | full
maiyulao-cad mcp --profile aec
```

### Node.js SDK

```js
const cad = require("maiyulao-cad");

const info = cad.inspect("drawing.dwg");
console.log(info.ok, info.inspect.layouts);

cad.crop("drawing.dwg", "preview.jpg", ["--max-px", "1400"]);
cad.exportPdf("drawing.dwg", "out.pdf", ["--layout", "all"]);
```

---

## 📊 Real-World Benchmarks

Tested on **900+ real-world engineering DWG/DXF drawings** (R12–R2018+, up to 41 MB / 486,000+ entities) and the [public open-source DWG benchmark suite](./docs/benchmark_public_dwg_suite.md) (Autodesk / LibreCAD / mlightcad):

| Metric | Legacy Stack (`ODA + ezdxf + PyMuPDF`) | **Maiyulao CAD (`v10.0.0` Pure Rust)** |
|---|---:|---:|
| Deployment Footprint | ~487 MB (Qt + ODA + Python + C++) | **~19 MB** single binary (`libc/libm` only) |
| 900-DWG Batch Success | Slow / hangs on 20 MB+ files | **901 / 901 passed** (median **31 ms / drawing**) |
| 23.6 MB Site Plan (486k entities) | Timeout (>4 min hung) | **~3.4 s** (full contours + 148 grounded labels + tables) |
| 30-File Unseen Blind Comparison | 29 / 30 passed (`222.4 s`) | **30 / 30 passed (`25.6 s`, 8.7× faster)** |
| Automated Test Suite | — | **146 Cargo + 155 Pytest passed** (`0` non-test `.unwrap()`) |

---

## 🔍 Keywords & Use Cases

`CAD AI Agent` · `AutoCAD MCP Server` · `DWG MCP` · `Pure Rust DWG Parser` · `Read DWG without AutoCAD` · `Zero ODA DWG Converter` · `DWG to Vector PDF` · `DWG to SVG` · `CAD BOM Takeoff` · `Quantity Takeoff` · `Floor Plan Room Area` · `CAD Revision Diff` · `DWG GIS Tiles` · `Claude Code CAD Plugin` · `Cursor CAD MCP` · `卖鱼佬看图王` · `CAD看图` · `AI审图` · `CAD自动算量` · `DWG转PDF` · `免ODA解析DWG` · `弱电建筑施工图解析`

---

## 📄 License

Released under the [MIT License](./LICENSE).
