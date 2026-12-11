# `maiyulao-cad` v11.0.0 全渠道推广文案包

以下文案均基于 `maiyulao-cad` v11.0.0 实测能力与已上线渠道整理，可直接复制发布到 **知乎 / 掘金 / V2EX / X (Twitter) / Reddit / 微信群 / 朋友圈**。

---

## 一、知乎 / 掘金 / 公众号技术长文版（中文）

**标题建议**：
- *别再拿截图喂大模型看 CAD 了！我用纯 Rust 写了个 ~21 MB 零依赖看图引擎，直接塞进 Claude / Cursor / Codex / Trae*
- *开源：卖鱼佬看图王 v11.0.0 —— 免 AutoCAD/ODA，让 AI Agent 精准算量、抓假尺寸、出矢量 PDF*

**正文核心模板**：
> 很多团队用 AI 做工程算量（BOM）或审图时，喜欢直接把 CAD 截图丢给视觉大模型，结果经常**幻觉严重**：密集图元糊成一团、嵌套块属性读丢、房间面积靠瞎猜，最致命的是**人工篡改的假尺寸（`DIMOVERRIDE`：画 1200mm 却手动标成 `"1500"`）在图片里完全看不出来**。
>
> 为此我开源了 **卖鱼佬看图王（`maiyulao-cad`）**（MIT 协议）：
> - **纯 Rust 单文件（~21 MB）**：免装 AutoCAD、免配 ODA/Qt/Xvfb，支持 Win / Mac / Linux / Android，100% 本地离线保密运行；
> - **精准算量 & 闭合净面积**：展开嵌套 `INSERT`/`MINSERT`/XREF 导出 Excel BOM CSV；`--like-bbox` 找炸开图元；解析曲线 `bulge` 与微缝愈合算出真实闭合房间净面积；
> - **抓假尺寸防篡改审图**：`audit` 自动比对真实几何锚点与标注文字，一秒揪出 `DIMOVERRIDE` 假尺寸；支持 `--domain aec`（建筑轴网/门窗表/天正 TArch）与 `--domain mcad`（形位公差/ISO 286）；
> - **RANSAC 自动对齐红线对比 & 可搜索矢量 PDF**：`diff --auto-align` 哪怕图纸平移旋转缩放也能对比出波浪云线红线 PDF；`render` 导出支持 `Ctrl+F` 搜索与图层开关（OCG）的矢量 PDF；
> - **原生内置 MCP Server**：已上线 **Official MCP Registry**、**魔搭 ModelScope MCP 广场**，并适配 **Claude Code / Cursor / Codex / Cline / Gemini CLI / Trae / WorkBuddy**。
>
> **极速体验**：
> ```bash
> # Linux / macOS / Android（国内镜像加速）
> GH_PROXY=https://gh-proxy.com curl -fsSL https://gh-proxy.com/https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.sh | sh
>
> # Windows PowerShell
> irm https://raw.githubusercontent.com/daugf2527/maiyulao-cad/main/install.ps1 | iex
> ```
> - **GitHub**：https://github.com/daugf2527/maiyulao-cad
> - **魔搭 MCP 广场**：https://www.modelscope.cn/mcp/servers/wodhfs/maiyulao-cad
> - **交流反馈 QQ 群**：`450053762`

---

## 二、X (Twitter) / Reddit / Hacker News 短平快版（英文）

> Tired of feeding blurred CAD screenshots to Vision LLMs (where faked `DIMOVERRIDE` dimensions are 100% invisible and room areas are hallucinated)?
>
> Meet **Maiyulao CAD (`maiyulao-cad`) v11.0.0** — a **~21 MB zero-dependency Pure-Rust** `.dwg` / `.dxf` engine & native MCP server (MIT):
> - **No AutoCAD, No ODA, No Python** — 100% local & air-gapped
> - **Deterministic BOM takeoff & curved closed-room net area**
> - **Instant `audit` catches tampered dimensions** + AEC (TArch) & MCAD PMI packs
> - **RANSAC-aligned `diff`** with wavy revision-cloud redline PDFs
> - **Ctrl+F searchable vector PDFs** (with OCG layers) & GIS Leaflet slippy tiles
>
> Live on **Official MCP Registry** (`io.github.daugf2527/maiyulao-cad`), **Claude Code / Codex / Gemini CLI / Vercel `skills.sh`**.
>
> GitHub: https://github.com/daugf2527/maiyulao-cad

---

## 三、微信群 / 朋友圈一句话转发版

> 开源了个纯 Rust 写的 CAD 看图 + AI 审图算量工具「卖鱼佬看图王」v11.0.0（MIT 开源，单文件仅 21MB，不用装 AutoCAD 和 ODA）：能让 Claude / Cursor / Trae / Cherry Studio 直接读 `.dwg/.dxf` 图纸、导出 BOM 表、算闭合房间净面积、抓手改假尺寸、做带云线的红线对比和可搜索矢量 PDF。已上线 Official MCP Registry 和魔搭 MCP 广场，欢迎 Star & 进 QQ 群 `450053762` 交流！
> https://github.com/daugf2527/maiyulao-cad
