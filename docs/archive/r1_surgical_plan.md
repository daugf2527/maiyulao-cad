# `maiyulao-cad` R1（`v11.2.0`）架构清债、真评测与多脑收敛外科手术总方案（`P0 → P1 → P2`）

> [!IMPORTANT]
> **方案基准与核心铁律（拒绝再打任何“旁路补丁”）**
> - **审计基线**：`main @ 86549b0`（`v11.1.0` 五 Crate 工作区，领先 `origin/main` 17 个提交）。
> - **病根定性**：从 `v6.0` 到 `v11.1.0`，历次迭代为了“快过局部验收脚本且不碰坏旧单测”，反复采取**只加新分支 / Mock 单测、不删旧展开器、不接通主干数据流、不重跑全量基线**的做法，导致：
>   1. **评测失真**：[baseline.json](../../scripts/eval/baseline.json#L1-L5) 停在 `v10.0.1`（`12b1bac`），[history.jsonl](../../scripts/eval/history.jsonl#L1) 仅 1 行 `fd67b90`；`T4` 仅测文件名弱近似、`T5` 面积真值未入总门禁、`T6` 与真 `L3` 为 `0`；**刚在 `HEAD @ 86549b0` 动态实测 `dev`（132 张有标题栏真图）发现 `drawing_title_candidate` 已从 `96.67%` 静默跌至 `82.58%`（`-14.1pp`）**。
>   2. **消融与词表边界失守**：`MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1`（假开关，掉 `0.76pp`，KV 字段 `1174 -> 1174` 未动）与 `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`（真开关，跌至 `63.64%`，狂掉 **`18.94pp` > `10pp` 红线**）双轨分裂；内核除已登记 3 处外另有 **5 处未登记词表/反向依赖**（`cad_protocol.rs`、`decode_ctx.rs`、`render.rs`、`protocol.rs`+`lib.rs` `TCH_*`、`v7_bridge.rs`）。
>   3. **体积与版本失控**：Release 二进制已涨至 **`25,497,296 bytes`（`25.50 MB` / `24.32 MiB`）**，距 `< 25.0 MiB` 断头台仅剩 `0.68 MiB`，CI 无体积门禁；全仓 17 个版本文件分裂为 `11.1.0 / 11.0.1 / 11.0.0`。
>   4. **假接线与多脑并存**：`1,902` 行的 [command_spec.rs](../../rust/crates/cad-plugin-api/src/command_spec.rs) 生产调用为 **`0`**（三份手写 Schema 并存）；双插件 Trait 生产实现为 **`0`**；[v7_bridge.rs](../../rust/cadpeek_rs/src/v7_bridge.rs#L462-L617) 多处硬编码 `0.0 / false / Vec::new()`；3 套平行 IR 与 6+ 套 `INSERT` 遍历（**22 个文件、89 处 `EntityType::Insert`**）持续制造同类 Parity Bug。
> - **施工铁律（Gate-First Strangler-Fig）**：每一阶段必须**先落地不可绕过的 CI 物理拦截脚本**（删代码行数上限、`rg` 出现次数上限、禁止反向 `domains::` 引用、体积字节上限、版本一致性、全量真基线对比），**不删旧代码或硬编码造假直接挂红 CI**。

---

## 0. 三阶段演进拓扑（`P0 立尺止血 → P1 拔桩真接 → P2 唯一 IR 物理拆核`）

```mermaid
flowchart TD
  subgraph P0["P0: 立尺与止血（真评测 + 四大 CI 硬门禁 + 退化/体积/版本清零）"]
    G0["新建 scripts/ci/verify_architecture_gates.py<br/>+ scripts/ci/sync_versions.py 接入 ci.yml"]
    AB["统一唯一消融开关 + 合并标题栏几何候选打分器<br/>(dev 召回 >=95%, 真消融跌落 <=10pp)"]
    LEX["清零内核 5 处未登记词表与 domains:: 反向依赖<br/>(decode_ctx / protocol / cad_protocol / render / v7_bridge)"]
    BIN["Release 瘦身 (opt-level='z', lto='fat', cgu=1, 保留 unwind)<br/>25.5MB -> <=21MB (CI 硬卡 <=23.0 MiB)"]
    EVAL["补齐真 T4(四字段真值) + T5(面积入库) + T6(合成Diff) + 真 L3(60+ QA)<br/>重跑并冻结 HEAD 全新 baseline.json & history.jsonl"]
    G0 --> AB & LEX & BIN --> EVAL
  end

  subgraph P1["P1: 拔桩与真接线（消灭 v6~v7 半截子悬空模块）"]
    CS["删除 cli_schema.rs / mcp_stdio.rs 重复 JSON (>1500行)<br/>100% 接入 command_spec + Clap CommandFactory 反射对拍"]
    VB["拔除 v7_bridge.rs 硬编码 0.0/false/Vec::new()<br/>打通 titleblock_aliases / semantic_layers / DIESEL / 注释比例尺"]
    TR["4 个 Enabler + 3 个 Domain 正式实现双插件 Trait<br/>清除 scene_ir / batch_frames 残余 Instant::now() 墙钟截断"]
    CS & VB & TR
  end

  subgraph P2["P2: 终结多脑分裂（唯一 CanonicalScene + 唯一 INSERT 展开 + cad-kernel 物理拆仓）"]
    KR["物理拆出 rust/crates/cad-kernel (Cargo 编译期禁止依赖 domains)"]
    IR["NormalizedScene + RichSceneIR + lib.rs 裸视图三合一为 CanonicalScene<br/>(VisualStyleId + ClipId + DrawRank + InstancePath)"]
    DEL["绞杀者物理删码 >=6,500 行：lib.rs <=6,000 行<br/>全仓生产态 EntityType::Insert 展开收敛至唯一 expander.rs"]
    KR --> IR --> DEL
  end

  P0 --> P1 --> P2
```

---

## 一、 Phase P0：立尺与止血（先把尺子与物理防火墙焊死在 CI 上）

### P0-1. 统一消融开关 & 根治标题栏 `-14.1pp / -18.94pp` 退化

#### 1. 病灶精确根因
- **消融开关分裂**：
  - [domains/titleblock.rs](../../rust/cadpeek_rs/src/domains/titleblock.rs#L121-L134) `lexicon_ablation_enabled()` 只认 `MAIYULAO_DISABLE_DOMAIN_LEXICONS` 与 `MAIYULAO_NO_TITLEBLOCK_LEXICON`；
  - [lib.rs](../../rust/cadpeek_rs/src/lib.rs#L13994-L13995) 和 [phase3_eval.py](../../scripts/eval/phase3_eval.py#L81) 却用 `MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1`——它只关了 `lib.rs` 末尾一个布尔值，既没关 `match_canonical_tb_label` 标签提取，也对 `cad_protocol.rs` **100% 无效**！
- **`-14.1pp` 静默退化与 `-18.94pp` 消融雪崩根因**：
  - [lib.rs](../../rust/cadpeek_rs/src/lib.rs#L13283-L13315) `extract_title_block_layered_rs` 让 `cad_protocol::extract_protocol_title_block` 与 `extract_pslg_title_block` 抢先 `return Some(tb)`：
    1. 在 [cad_protocol.rs](../../rust/cadpeek_rs/src/cad_protocol.rs#L1269-L1275)（`attrib_attdef_schema`）中：一旦属性块未命中显式 `"图名"/"TITLE"` 标签（或开启词表消融），直接令 `drawing_title_candidate = None` 返回，**完全跳过了几何字高/版面候选打分**！
    2. 在 [cad_protocol.rs](../../rust/cadpeek_rs/src/cad_protocol.rs#L2394-L2450)（`pslg_2cell`）中：另起炉灶写了一套仅 40 行的简陋打分器（无视跨列宽度占比、无视右中区版面拓扑、无视纯英文数字图号密度惩罚、无视顶行单位名与中行图名的几何主次），把 [lib.rs](../../rust/cadpeek_rs/src/lib.rs#L13620-L13905) 原本在 `dev` 上 `96.67%` 的成熟几何打分器架空！

#### 2. 外科手术步骤
1. **开关三名合一**：
   - 在 [domains/titleblock.rs](../../rust/cadpeek_rs/src/domains/titleblock.rs#L121-L134) `lexicon_ablation_enabled()` 中同时识别：
     `["MAIYULAO_DISABLE_DOMAIN_LEXICONS", "MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN", "MAIYULAO_NO_TITLEBLOCK_LEXICON"]`。
   - 删除 [lib.rs](../../rust/cadpeek_rs/src/lib.rs#L13995) 的私有环境变量判断，统一调用 `!crate::domains::titleblock::lexicon_ablation_enabled()`。
2. **四路标题栏统一汇入唯一几何候选打分器**：
   - 定义统一纯几何单元格中间结构 `CanonicalTbGridCell { row: usize, col: usize, col_span: usize, bbox: [f64; 4], max_text_height: f64, text: String }`；
   - **物理删除** [cad_protocol.rs](../../rust/cadpeek_rs/src/cad_protocol.rs#L2394-L2450) 的重复简陋打分循环；
   - 无论标题栏来自 `attrib_attdef_schema`（将块内可见 `ATTRIB` 按世界坐标文本框聚类成虚拟网格单元格）、`native_table`、`pslg_2cell` 还是 `grid_table`，当 `drawing_title` 为 `None`（含消融态）时，**100% 统一调用同一个纯几何候选打分器 `score_title_block_candidate_unified`**！
   - 在 `score_title_block_candidate_unified` 中强化**零词表纯格式/几何判据**（确保关掉全部中英德日韩词表后仍稳健）：
     - 纯格式 BNF 剔除：`parse_scale_bnf`（`1:N`、`N:1`）、`is_valid_date_bnf`（ISO 数字日期）、图号编码特征（ASCII 大写字母+数字+连字符占比 $\ge 0.80$ 且无长空格短语，如 `S1-04`、`KC153-65`）；
     - 版面几何权重：字高分位排名（Top-1 / Top-2 字高）、单元格面积与跨列宽度比（`cell_width / tb_width >= 0.28` 加权，窄列 `width_ratio < 0.16` 且字符数 $\le 3$ 的人名签名格降权）、垂直带位（当 `row == 0` 顶栏与中下栏 `row >= 1` 同时出现大字且中下栏字高 $\ge 0.95 \times h_{\text{row0}}$ 时，中下栏主图名优先于顶栏建设/设计单位横幅）。
3. **文档诚实对齐**：用实测结果更新 [heuristic_governance.md](../heuristic_governance.md#L20)（删除失真的 `0.8pp` 描述，写入修后实测双开关一致的 `dev` / `holdout` / `intl` 消融跌落值）。

#### 3. 硬验收标准
- `MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1` 与 `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1` 在 `dev` 全集产生 **`100%` 逐字节一致**的 `title_block` JSON（不一致图数从 `26/132` 归 **`0`**）；
- `dev` 集 `drawing_title_candidate` 基线召回率从 `82.58%` 恢复至 **`>= 95.0%`**，真实全词表消融跌落严格 **`<= 10.0pp`**。

---

### P0-2. 内核 ↔ Domain 物理边界清零与源码 AST 白名单自动门禁

#### 1. 待清理的 5 处未登记泄漏 + 3 处积压 Backlog 清单

| 违规模块 | 具体行号与违规内容 | 外科剥离手术方案 |
|---|---|---|
| [decode_ctx.rs](../../rust/cadpeek_rs/src/decode_ctx.rs#L220-L234)（及 `L506-515`） | 6 处直接反向调用 `crate::domains::aec::{has_rebar_private_codes, classify_rebar_shx_font, replace_rebar_private_codes}` | 在 `decode_ctx.rs` 定义无领域语义的钩子类型 `pub type PrivatePuaDecoderFn = fn(&str, &str, Option<&ShxFontRegistry>) -> (String, bool);`，由上层初始化注入（且在 `lexicon_ablation_enabled()` 时自动停用领域字库名猜测，仅保留真实 `.shx` 字形轮廓几何拓扑识别）。`decode_ctx.rs` 对 `domains::` 引用清零为 **`0`** |
| [protocol.rs](../../rust/cadpeek_rs/src/protocol.rs#L108-L139) & [lib.rs](../../rust/cadpeek_rs/src/lib.rs#L1059)（及 `L1390-1410`） | 硬编码 `TCH_* / TARCH / TIANZHENG / TDBWALL` 及 `WALL / DOOR / WINDOW / AXIS` | 将 `classify_tarch_class` 整体迁入 [domains/tarch.rs](../../rust/cadpeek_rs/src/domains/tarch.rs)；`protocol.rs` 仅保留纯几何参数化结构体（线性双边段、圆弧开口、网格轴、柱截面、标高符号），零厂商前缀 |
| [cad_protocol.rs](../../rust/cadpeek_rs/src/cad_protocol.rs#L341)（及 `L815-2558`） | 23 行 **27 个中文字面量** + 15 处调用 `domains::titleblock::*` | 拆分为两层：`cad_protocol.rs` 仅保留**纯几何 PSLG 面提取、原生 `ATTDEF/AcDbTable` 网格拓扑提取与纯数字 BNF 校验**（输出无词表的 `RawTitleBlockStructure`）；所有中英德日韩标签匹配与槽位归属整体下沉至 `domains/titleblock.rs::bind_titleblock_semantics(&RawTitleBlockStructure, &RulePack)` |
| [render.rs](../../rust/cadpeek_rs/src/render.rs#L1096-L1170) | 5 行 **5 个中文字面量**（`实线`、`点画`、`点划`、`虚线`） | `acadrust` 已提供 `LineType.elements` 精确虚实段数组；当线型表缺失需按名称兜底时，将自然语言线型名映射迁入 `domains/linetype_aliases.rs`（`render.rs` 仅保留 DXF 标准 `CONTINUOUS / BYLAYER / BYBLOCK / ACAD_ISO01..15` 协议常量） |
| [v7_bridge.rs](../../rust/cadpeek_rs/src/v7_bridge.rs#L355-L372)（及 `L584`）+ Backlog 三文件（`batch_frames.rs` 23 处、`fidelity_ext.rs` `底图`、`lib.rs` 表头后缀 28 处） | `抗震等级/抗震设防`、`图框/标准框`、`底图`、`一览表/特性表/参数表/工程量表` | 全部迁入对应 `domains/{aec,titleblock}.rs` 并统一受 `lexicon_ablation_enabled()` 门控；核心仅保留国际标准物理单位符号与制图量纲格式解析模块 `src/format_units.rs`（`mm/cm/m/in/ft` 及其国标双语单位文本声明，精确锁定白名单行数） |

#### 2. 新增自动 CI 守卫：`scripts/ci/verify_architecture_gates.py`
在每次 `cargo test` / `pytest` / GitHub Actions CI 中自动扫描全仓 `.rs`（剥离注释与 `#[cfg(test)]` 模块）：
1. **禁止反向引用断言**：核心模块（`decode_ctx.rs`, `scene_ir.rs`, `rich_ir/**`, `protocol.rs`, `cad_protocol.rs`, `curves.rs`, `render.rs`, `pdf_export.rs`, `svg_labels.rs`, `fidelity_ext.rs`, `topology.rs`, `batch_frames.rs`）中出现 `domains::` 的次数必须 **`== 0`**；
2. **CJK 与厂商词表零逃逸断言**：除 `src/domains/**`、`src/format_units.rs`（上限锁死 `<= 45` 个量纲/日期格式词且逐个登记）及 CLI 帮助文案（`<= 3` 处）外，其余所有内核文件生产态 CJK 字符串字面量 **`== 0`**，厂商特征串（`TCH_`、`TIANZHENG`、`AECC_`）**`== 0`**！

---

### P0-3. Release 二进制瘦身（`25.50 MB → <= 21.0 MB`）与 CI 体积硬上限

> [!CAUTION]
> **已核实的致命陷阱：严禁开启 `panic = "abort"`！**
> `readelf -SW` 显示当前 `maiyulao-cad`（`25,497,296 bytes` = `24.32 MiB`）中 `.eh_frame` + `.eh_frame_hdr` + `.gcc_except_table` 占了 `3.10 MiB`，但 [mcp_stdio.rs](../../rust/cadpeek_rs/src/mcp_stdio.rs#L448)、[lib.rs](../../rust/cadpeek_rs/src/lib.rs#L1322) 和 [explode_bridge.rs](../../rust/cadpeek_rs/src/rich_ir/explode_bridge.rs#L113) 依赖 `std::panic::catch_unwind` 隔离单张畸形 DWG 在 `acadrust` 内部的 panic，防止常驻 MCP 服务进程崩溃。因此**必须保持 `panic = "unwind"`**，通过跨编译单元全局死代码消除（Fat LTO + 单 CGU）与特性裁剪瘦身！

#### 外科手术步骤
1. 修改 [rust/cadpeek_rs/Cargo.toml](../../rust/cadpeek_rs/Cargo.toml#L87-L90)：
   ```toml
   [profile.release]
   opt-level = "z"
   lto = "fat"
   codegen-units = 1
   strip = "symbols"
   ```
2. 审视并裁剪冗余依赖特性：检查 `image` crate（当前开了 `["png", "jpeg", "bmp", "tiff", "webp"]`）中全仓仅读取/写入实际用到的格式（若 `webp`/`tiff` 无 CAD 光栅引用则移除重型编解码表），配合 P1-1 删除 `cli_schema.rs` + `mcp_stdio.rs` 重复的数千行静态 Schema 字面量，预计将二进制从 `24.32 MiB` 压降至 **`18.5 ~ 20.8 MiB`**。
3. 在 [.github/workflows/ci.yml](../../.github/workflows/ci.yml#L29-L35) 的 `rust-cli` Job 与 `scripts/ci/verify_architecture_gates.py` 中加入硬门禁：
   - 打印 ELF `.text / .rodata / .eh_frame` 各段精确字节数；
   - **硬断言 `st_size <= 24_117_248`（`23.0 MiB`）**（比旧单测 `25.0 MiB` 提前 `2 MiB` 熔断报警）。

---

### P0-4. 全仓 17 处版本号单一真源同步器（`scripts/ci/sync_versions.py`）

新建 `scripts/ci/sync_versions.py` 并接入 `.github/workflows/ci.yml`（`python3 scripts/ci/sync_versions.py --check`）与 `.github/workflows/release.yml`：
1. **Tier A — 源码与全生态插件清单版本（13 个文件必须 `100%` 恒等于 `rust/cadpeek_rs/Cargo.toml` 的 `version`）**：
   - 5 个 Rust Crate：`rust/cadpeek_rs/Cargo.toml`、`rust/crates/{cad-plugin-api,cad-enablers,cad-standards,cad-sidecar}/Cargo.toml`
   - Python & Node：`pyproject.toml`、`package.json`
   - MCP & Agent 插件市场：`server.json`、`gemini-extension.json`、`.claude-plugin/plugin.json`、`.claude-plugin/marketplace.json`、`.codex-plugin/plugin.json`、`.agents/plugins/marketplace.json`、`.cursor-plugin/plugin.json`
2. **Tier B — 预编译二进制回退版本与内置 SHA-256（4 个文件必须彼此一致且校验和完整）**：
   - [Formula/maiyulao-cad.rb](../../Formula/maiyulao-cad.rb)、[install.sh](../../install.sh)、[install.ps1](../../install.ps1)、[npm/scripts/postinstall.js](../../npm/scripts/postinstall.js)
   - **防 `404` 规则**：未打新 Release Tag 前，Tier B 允许且必须统一指向**最新已发布线上 GitHub Release 版本**（当前 `v11.0.0`，防止用户跑 `brew` / `install.sh` 拉取尚未发布的 `v11.1.0` 二进制报 `404`）；一旦触发 tag 发布流水线（`release.yml` 构建出 6 平台 `SHA256SUMS.txt`），自动运行 `python3 scripts/ci/sync_versions.py --sync-release-sha256 dist/SHA256SUMS.txt --version <TAG>` 一次性刷齐 Tier B 全部 4 个文件并校验 `--require-tag-match`！

---

### P0-5. 补齐真 `T4 / T5 / T6 / L3` 评测体系并在 `HEAD` 重跑冻结全量基线

对照 [agent_requirements.md](../agent_requirements.md#L19-L49) 逐项补齐缺失评测器，杜绝“近似指标冒充真值、蜕变测试冒充 L3”：

| 评测层/任务 | 新增/改造脚本与真值文件 | 评测口径与硬门禁阈值 |
|---|---|---|
| **`T4` 标题栏四字段真值评测** | `scripts/eval/t4_titleblock_eval.py`<br/>+ `tests/fixtures/eval_t4_titleblock_gt.jsonl`（公开 15 图 + 10 张 ISO/ASME/DIN/JIS/KS/GB 异构样图人工四字段真值）<br/>+ `$CADPEEK_EVAL_DATA/t4_dev_sha_gt.jsonl`（本地 SHA-16 索引 60+ 张 `dev_disjoint` 人工核验真值，零私有路径入仓） | 逐字段独立计算 `drawing_title`、`drawing_no`、`scale`、`date` 的精确 Precision / Recall（拒绝值不计错，`null` 允许）及 `drawing_title_candidate` Recall + 全词表消融跌落。<br/>**门禁**：四结构化字段 `P >= 0.95`，`candidate R >= 0.85`，全词表消融跌落 `<= 10.0pp` |
| **`T5` 工程量（面积+线长+块计数）全量接入** | `scripts/eval/t5_quantities_eval.py`（整合 [t5_oracle.py](../../scripts/eval/t5_oracle.py) Shapely/ezdxf 可见可打印平面面并集真值 + `oracle_length` + 块展开 BOM 计数），正式接入 [run_all.py](../../scripts/eval/run_all.py) | 1. 合成解析曲线（圆/椭圆/凸度弧/捏合孔）面积相对误差 `<= 1e-6`；<br/>2. 真图 `total_gross_area` / `total_net_area` 相对独立 Shapely 真值误差中位数 `<= 1e-4`、达标率（`<= 0.5%`）记入 `baseline.json`；<br/>3. 跨原语守恒 `measure == loops == audit` 净面积不一致数 **`== 0`** |
| **`T6` 版本修订 `diff` 合成变异基准** | `scripts/eval/t6_diff_eval.py`（同时接入 `ci_gate.py` 公开集与 `run_all.py` 私有集） | 对真实 DXF/DWG 自动施加确定性合成编辑（每图随机注入 $N \in [5, 25]$ 处：①新增图元 ②删除图元 ③平移 `> tol` vs 微抖动 `< tol` ④改文字/`ATTRIB` ⑤负控：闭合多段线炸成散 `LINE` 不得误报变更），运行 `maiyulao-cad diff --tol <tol> --json` 核对恢复集合。<br/>**门禁**：变更实体恢复 **`Precision >= 0.95` 且 `Recall >= 0.95`**，炸开等价负控误报 **`== 0`** |
| **真 `L3` 端到端 Agent 任务问答评测** | `scripts/eval/l3_agent_qa_eval.py`<br/>+ `tests/fixtures/eval_l3_qa_public.jsonl`（**60+ 道**跨 15 张公开 DWG 与多图套图的人工标注工程问答）<br/>+ `$CADPEEK_EVAL_DATA/l3_dev_sha_qa.jsonl`（50+ 道本地 SHA 索引工程问答） | 1. 先在 [ci_gate.py](../../scripts/eval/ci_gate.py#L157) 将原 `[L3 ]` 诚实正名为 `[INV] Metamorphic Invariants`；<br/>2. 新增真 `[L3 ] Agent Task QA`：覆盖 7 大原语真实 Agent 消费场景（查说明条文、读特定轴线尺寸、局部 bbox 检索、读图名图号比例、算闭合净面积与图块 BOM、规范审计、两版图纸找变更），每题含精确提取器与容差断言。<br/>**门禁**：公开集 `60+` 题准确率 **`>= 95.0%`**，每次发版写入 `history.jsonl` |
| **全量重跑与基线刷新** | `scripts/oracle_eval.py` + `scripts/eval/run_all.py` + `four_split_report.py` + `sweep.py`（`±30%` 阈值扰动无 `>5pp` 悬崖） | 在 `HEAD` 上完整重跑四列隔离语料（`intl_public` / `in_domain_dev` / `cross_industry_ood` / 发版只读聚合 `disjoint_holdout`），将 `v10.0.1` 归档至 `history.jsonl`，用 `HEAD` 新鲜实测数据更新 `scripts/eval/baseline.json` 与 `history.jsonl` |

---

## 二、 Phase P1：拔桩与真接线（兑现 `v6 ~ v7` 已写模块的全部真实战力）

### P1-1. 砍掉三份重复手写 Schema，100% 接入 `command_spec.rs` + Clap 反射对拍
- **病灶**：[command_spec.rs](../../rust/crates/cad-plugin-api/src/command_spec.rs) 写了 `1,902` 行，但 [cli_schema.rs](../../rust/cadpeek_rs/src/cli_schema.rs)（`742` 行）和 [mcp_stdio.rs](../../rust/cadpeek_rs/src/mcp_stdio.rs)（`3,616` 行）对它 **0 调用**。
- **外科手术**：
  1. 将 `cli_schema::build_top_schema()` 与 `build_command_schema(name)` 整体替换为直接调用 `cad_plugin_api::generate_cli_schema_json()` 与 `generate_command_cli_schema_json(name)`（注入当前 `CORE_VERSION`），**把 `cli_schema.rs` 从 `742` 行删减至 `<= 60` 行**！
  2. 将 `mcp_stdio.rs` 中手写的 `tools_list` 巨型 JSON 数组整体替换为 `cad_plugin_api::generate_mcp_tools_list(McpProfile::parse(profile_str))`，**物理删掉 `mcp_stdio.rs` 中 `~850` 行重复 JSON Schema 定义**！
  3. 在 [src/bin/cadpeek_rs.rs](../../rust/cadpeek_rs/src/bin/cadpeek_rs.rs) 新增编译期单测 `test_clap_ast_matches_command_spec_1_to_1`：通过 `<Cli as clap::CommandFactory>::command()` 遍历所有公开子命令与全部 `Arg`（长短名、是否必填、布尔/数值类型、枚举可能值），与 `cad_plugin_api::COMMAND_SPECS` 双向集合相等断言——以后任何人在 Clap 加了参数漏写 `command_spec`（或反之），`cargo test` 当场失败！

### P1-2. 拔除 `v7_bridge.rs` 硬编码桩值 & 接通规则包/Enablers 主干数据流
- **病灶与逐点接线手术**：
  1. **消灭 [v7_bridge.rs](../../rust/cadpeek_rs/src/v7_bridge.rs#L292-L620) 顶层浅扫描与 4 处硬编码假数据**：
     - 废除只扫顶层 `doc.model_space_entities()` 的半残循环，改为从块展开后的场景图元统计真实指标：
       - `ZeroLayerStyleCluster.{parallel_pair_ratio, long_line_ratio}`：对 `0` 图层各 `(aci, lineweight, linetype)` 簇内的线段用 `RTree` 计算真实平行双线配对占比（间距 $\in [0.5 h_{\text{text}}, 8 h_{\text{text}}]$、重叠率 $\ge 0.6$）与跨图幅长线占比（长度 $\ge 0.25 \times D_{\text{sheet}}$），使反问场景 3 真正认出“白粗平行双线=墙、红点划长线=轴网”；
       - `gap_histogram`：从平面图度为 1 的悬挂端点 `RTree` 最近邻距离分布构建真实直方图（统计 `(0.05..2.5] mm` 微缝峰值与 `[600..1500] mm` 门窗洞口峰值），**激活反问场景 4（`closure_policy`）**；
       - `CalibratedDimStats.{median_dim_ratio, has_untoleranced_dims}`：从 `scene.dim_samples` 与 `EntityType::Dimension` 公差属性提取真实中位比例因子和未注公差线性尺寸存在标记，**激活反问场景 5（`general_tolerance`）**。
  2. **打通 `.maiyulao-context.toml` 的 `[titleblock_aliases]` 与 `[semantic_layers]`**：
     - 将 `&pack.titleblock_aliases` 传入 `domains/titleblock.rs`，使自定义标签（如 `drawing_no = ["卷册检索号", "档案号"]`）直接产出顶层 `title_block.drawing_no`；
     - 将 `&pack.semantic_layers` 传入 `domains/aec_rooms.rs` 与 `domains/aec.rs`，当 `0` 图层脏图命中 `{ layer = "0", aci_color = 7, min_lineweight_mm = 0.30 } -> wall` 时，虚拟墙线直接参与跨门弧房间封口净面积计算与轴网核对！
  3. **打通 `cad-enablers` 的 `DIESEL` 字段求值与注释性比例尺过滤**：
     - 在 `DocDecodeCtx::from_doc` 初始化时调用 `cad_enablers::evaluate_document_fields(doc)` 回填 `ctx.field_values`，使 `inspect.texts`、`query`、`title_block` 读到最新动态求值文本而非过期 `####` 缓存；
     - 在场景展开层读取 `cad_enablers` 的 `object_context_data`：当 `$ANNOALLVISIBLE == 0` 且图元挂有注释性比例尺字典但**不包含**当前激活 `$CANNOSCALE`（或视口注释比例）时默认隐藏该重影标注（并在注释比例匹配时应用该比例对应的 `MTextContext / DimContext` 独立插入偏移坐标）。

### P1-3. 正式实现 `CustomObjectEnabler` & `DomainAnalyzer` 双插件 Trait
- 在 `rust/crates/cad-enablers` 中为 `TarchEnabler`（`TCH_*`）、`AcadArchEnabler`（`AEC_*`）、`Civil3dEnabler`（`AECC_*`）、`Map3dEnabler`（`ADE_OBJECTDATA`）正式 `impl CustomObjectEnabler`，统一注册进 `EnablerRegistry`；
- 在领域层为 `TitleblockAnalyzer`、`AecDomainAnalyzer`、`McadDomainAnalyzer` 正式 `impl DomainAnalyzer`，只读借用场景视图、`&RulePack` 与 `&mut ElicitationCollector`；
- 在 `verify_architecture_gates.py` 增加硬门禁：非测试代码中 `impl CustomObjectEnabler` $\ge 4$ 且 `impl DomainAnalyzer` $\ge 3$。

### P1-4. 清零残余墙钟 `Instant::now()` 截断 & 铺开 `rule_telemetry`
- **确定性整改**：将 [scene_ir.rs](../../rust/cadpeek_rs/src/scene_ir.rs#L6210)（及 `L7263`）和 [batch_frames.rs](../../rust/cadpeek_rs/src/batch_frames.rs#L2728)（及 `L2892`）中用于跳出循环的 `Instant::now()` 墙钟预算，100% 替换为**纯确定性操作步数上限**（`MAX_NODING_INTERSECTIONS`、`MAX_FACE_WALK_STEPS`、`MAX_FRAME_CANDIDATE_PAIRS`），触顶时统一置 `degraded = true` 并推入 `degraded_reasons`。CI 门禁扫描内核几何/版面算法模块中 `Instant::now` 出现次数 **`== 0`**。
- **启发式命中遥测全覆盖**：按 [heuristic_governance.md](../heuristic_governance.md#L14) 契约，在 `domains/{titleblock,aec,aec_rooms,mcad}` 与 `batch_frames` 全部启发式分支补齐 `rule_telemetry::record_hit("<module>.<rule_id>")`（覆盖 $\ge 25$ 条规则 ID），支持在 debug 评测跑批后直接导出零命中死规则清单。

---

## 三、 Phase P2：终结多脑分裂（唯一 `CanonicalScene` IR、唯一 `INSERT` 展开与物理拆出 `cad-kernel`）

在 P0 全量真评测安全网和 P1 插件接口就绪后，用 **4 步绞杀者迁移（每步独立过全量回归 + 物理删旧代码）** 彻底消灭“3 套 IR + 6 套 `INSERT` 遍历”的历史顽疾。

### P2-1. 物理拆出 `rust/crates/cad-kernel`（编译器级单向依赖锁）
建立 `rust/crates/cad-kernel`，迁入纯协议与几何底座：
- `decode_ctx.rs`（显式编码上下文 + SHX 字形轮廓解析 + 动态字段表 + 外部钩子槽）
- `transform.rs` & `curves.rs`（完整 3D `Matrix4` 齐次链 + 叶节点 2D SVD 共形分解 `Circle/Arc -> Ellipse` + 唯一三次拟合点/NURBS 样条与 Gauss–Legendre 椭圆弧积分）
- `expander.rs`（全仓**唯一**递归 `INSERT` / `MINSERT` / `XREF` / `XCLIP(group 70)` / `WIPEOUT` 绘制序遮挡 / 注释性比例尺过滤展开器）
- `canonical_scene.rs`（唯一真源场景 IR + `RTree` 空间索引）
- `planar_loops.rs`（曲线保持半边图 `CurvedHalfEdge` + 对偶图 BFS 奇偶深度内孔扣减 + `--gap-tol` 悬挂点吸附）
- `format_units.rs`（纯量纲齐次性与 `$INSUNITS` / `DIMLFAC` / 双语物理单位格式解析）

**物理隔离效果**：`cad-kernel/Cargo.toml` **不依赖**任何领域或外挂 Crate，从 Rust 编译器层面根绝内核回调 `domains::*` 的可能！

### P2-2. 三套平行 IR 融合为唯一 `CanonicalScene` 的精确数据结构设计
对比现有 `NormalizedScene`（[scene_ir.rs](../../rust/cadpeek_rs/src/scene_ir.rs#L1848)）与 `RichSceneIR`（[rich_ir/mod.rs](../../rust/cadpeek_rs/src/rich_ir/mod.rs#L535)），两者 85% 的块展开、矩阵变换、视口投影、裁剪、文字清洗完全重复，`RichSceneIR` 仅多出渲染所需的视觉样式与填充纹理。统一设计如下：

```rust
pub struct CanonicalScene {
    pub path: String,
    pub active_layout: String,
    pub layout_selection_reason: &'static str,
    pub ucs_deg: f64,
    pub units: DrawingUnits,
    pub layers: LayerTable,
    /// 去重样式表：ACI/TrueColor/CTB 解析后 RGB、线宽 mm、虚线 pattern、$PSLTSCALE
    pub visual_styles: Vec<ResolvedVisualStyle>,
    /// 视口与反向/多边形 XCLIP 裁剪栈
    pub clip_regions: Vec<ClipRegion>,
    /// 唯一叶原语序列（按 SortEntitiesTable DRAWORDER 确定性全序排列）
    pub entities: Vec<CanonicalEntity>,
    /// 完整块实例谱系（含嵌套 instance_path: SmallVec<[u64; 4]> 与动态块/ATTRIB 快照）
    pub block_instances: Vec<BlockInstanceRow>,
    /// 空间索引（由全部 7 大原语只读共享）
    pub entity_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub block_rtree: RTree<GeomWithData<Rectangle<[f64; 2]>, usize>>,
    pub text_rtree: RTree<GeomWithData<[f64; 2], usize>>,
    /// 精确有限图元包围盒 vs 抗飞点图幅包围盒（一处计算，7 动词恒等！）
    pub extents_bbox: Option<[f64; 4]>,
    pub sheet_bbox: Option<[f64; 4]>,
    pub bbox_outliers_excluded: usize,
    pub space_scales: BTreeMap<String, f64>,
    pub dim_samples: Vec<DimScaleSample>,
    pub calibrated_scale: Option<CalibratedScale>,
    /// 懒加载缓存：闭合环拓扑（供 measure / audit / aec_rooms 共用）与光栅填充笔画（仅 render 按需触发）
    cached_loops: OnceLock<CachedAllLoops>,
    cached_render_overlays: OnceLock<RenderOverlays>,
    /// 统一降级与诊断计数器
    pub diagnostics: SceneDiagnostics,
}
```
每个 `CanonicalEntity` 仅额外携带 **8 字节**视觉索引（`style_id: u32, clip_id: u16, flags: u16`），使非渲染命令（`inspect / query / measure / audit / diff`）保持零光栅开销，而 `render / pdf_export / svg_labels` 直接读取同一批世界坐标原语与包围盒，从根源上保证 `inspect.bbox == query.bbox == render.bbox == pdf.bbox`！

### P2-3. 四步绞杀者切换与物理删旧代码清单
1. **Step 2A（切 `inspect`）**：将 `lib.rs` 中的 `collect_block_annotations`（`L8598`）、`exact_insert_bbox_mat4`（`L4337`）、`compute_block_bbox_rec`（`L3352`）、`expand_insert_boxes_rec`（`L3609`）、`entity_bbox_rotated_indexed`（`L3808`）、`collect_unit_texts_rec`（`L7159`）、`collect_ortho_recursive`（`L11992`）全部切到读取 `&CanonicalScene`，**物理删除 `lib.rs` 内全部 15+ 个私有递归块遍历函数**；
2. **Step 2B（切 `render / pdf / svg`）**：将 `render.rs`、`pdf_export.rs`、`svg_labels.rs` 切到消费 `&CanonicalScene`（及按需 `cached_render_overlays`），**物理删除 `rich_ir/normalize.rs::visit_entity` 独立展开器（削减 `~3,000` 行重复展开代码）**；
3. **Step 2C（切 `audit / diff`）**：将 `topology.rs` 的 `audit_doc_filtered_with_source`（`L540`）与 `extract_diff_entities_aligned`（`L2506`）切到消费两份 `CanonicalScene`（利用 `CanonicalEntity.instance_path` 与块局部几何指纹兼顾块级与展开级 diff），**物理删除 `topology.rs` 内独立 `INSERT` 递归**；
4. **Step 2D（切领域与外挂层）**：将 `domains/arrow_attr.rs::emit_shape`（第 5 套 `INSERT` 递归）、`domains/mcad.rs`、`domains/aec_rooms.rs` 及 `cad-sidecar/{lisp_probe,stroke_ocr,project_graph}` 统一改为消费 `&CanonicalScene`！

### P2-4. 绞杀者删码 CI 硬门禁（写死在 `verify_architecture_gates.py`）
- **唯一块展开出口断言**：全仓生产代码（排除 `#[cfg(test)]` 及 `.dws` 块表定义头元数据读取）中匹配 `EntityType::Insert(` 的模块只允许 **`cad-kernel/src/expander.rs` 1 个文件**（从当前 `22` 个文件、`89` 处硬降至 **`1` 个文件**）！
- **巨石瘦身硬指标**：`rust/cadpeek_rs/src/lib.rs` 行数从 `18,727` 行压降至 **`<= 6,000` 行**；全仓净删重复遍历/包围盒/Schema 代码 **`>= 6,500` 行**。
- **`v6.5` 依赖同步验证**：在全套 `T1–T6 + L3 + 四列隔离语料` 绿灯保护下，升级 `i_overlay` 至 `9.3`，并验证评估 `acadrust` 上游 `SpatialIndex`（`#1120`）与视口 `0x8000`（`#1024`）补丁兼容性。

---

## 四、 并行施工文件边界矩阵（供 `Gemini 4 Neon` 多路零冲突推进）

若采用多 Agent 并行推进 **P0 + P1**（P2 因跨全局删改建议在 P0+P1 合流绿灯后单主线分 4 小步提交），各 Worker 文件边界严格互斥如下：

| 轨道 | 绑定模型 | 负责范围 | 独占可写文件边界（严禁越界） |
|---|---|---|---|
| **Track 1：CI 硬门禁、版本同步与体积瘦身** | `gemini-4-neon-high` | P0-3 + P0-4 | `scripts/ci/verify_architecture_gates.py`、`scripts/ci/sync_versions.py`、`tests/test_r1_architecture_gates.py`、`.github/workflows/ci.yml`、`.github/workflows/release.yml`、13 个 Tier-A 版本清单文件、`rust/cadpeek_rs/Cargo.toml`（仅 `[profile.release]` 与版本字段） |
| **Track 2：真评测体系（T4/T5/T6/L3）与基线重跑** | `gemini-4-neon-high` | P0-5 | `scripts/eval/t4_titleblock_eval.py`、`scripts/eval/t5_quantities_eval.py`、`scripts/eval/t6_diff_eval.py`、`scripts/eval/l3_agent_qa_eval.py`、`scripts/eval/ci_gate.py`、`scripts/eval/run_all.py`、`scripts/eval/phase3_eval.py`、`tests/fixtures/eval_t4_titleblock_gt.jsonl`、`tests/fixtures/eval_l3_qa_public.jsonl`、`scripts/eval/baseline.json`、`scripts/eval/history.jsonl` |
| **Track 3：标题栏退化修复、唯一消融与内核零词表剥离** | `gemini-4-neon-high` | P0-1 + P0-2 + P1-4 | `rust/cadpeek_rs/src/domains/titleblock.rs`、`rust/cadpeek_rs/src/domains/tarch.rs`、`rust/cadpeek_rs/src/cad_protocol.rs`、`rust/cadpeek_rs/src/decode_ctx.rs`、`rust/cadpeek_rs/src/protocol.rs`、`rust/cadpeek_rs/src/format_units.rs`、`rust/cadpeek_rs/src/render.rs`、`rust/cadpeek_rs/src/batch_frames.rs`、`rust/cadpeek_rs/src/fidelity_ext.rs`、`rust/cadpeek_rs/src/scene_ir.rs`（仅 `Instant::now` 步数化）、`docs/heuristic_governance.md` |
| **Track 4：`command_spec` 真统一、`v7_bridge` 拔桩与双 Trait 落地** | `gemini-4-neon-high` | P1-1 + P1-2 + P1-3 | `rust/crates/cad-plugin-api/**`、`rust/crates/cad-enablers/**`、`rust/cadpeek_rs/src/cli_schema.rs`、`rust/cadpeek_rs/src/mcp_stdio.rs`、`rust/cadpeek_rs/src/v7_bridge.rs`、`rust/cadpeek_rs/src/bin/cadpeek_rs.rs`、`rust/cadpeek_rs/src/domains/{aec.rs,aec_rooms.rs,mcad.rs}` |

> **编译缓存纪律**：所有 Worker 一律使用 `cargo +1.98.0`，**严禁**在命令行传 `RUSTFLAGS="-D warnings"`（各 Crate `Cargo.toml` 已内置 `[lints.rust] warnings = "deny"` + 本机 `mold 3.0.0`，避免击穿 180+ 依赖缓存）；合流 commit 后必须重编 Release CLI 与 `maturin develop --release` 保证 `test_build_consistency.py` 三端 `build_id` 100% 一致。

---

## 五、 终局总验收命令与硬量化过线矩阵

每一阶段收口前必须顺序跑通以下全部新鲜命令且 `exit 0`：

```bash
# 1. 架构硬门禁（体积 <=23MiB、17文件版本同步、内核 0 domains:: 反向引用、0 越界 CJK/厂商词表、0 内核 Instant::now、P2 唯一 Insert 出口）
.venv/bin/python scripts/ci/sync_versions.py --check
.venv/bin/python scripts/ci/verify_architecture_gates.py --phase p2

# 2. 全工作区 Rust 单元测试（含 Clap CommandFactory <-> CommandSpec 1:1 反射对拍）
(cd rust/cadpeek_rs && cargo +1.98.0 test --workspace --no-default-features --features cli)
for c in cad-kernel cad-plugin-api cad-enablers cad-standards cad-sidecar; do
  (cd rust/cadpeek_rs && cargo +1.98.0 test --manifest-path "../crates/$c/Cargo.toml" --target-dir target)
done

# 3. Release 单二进制重编 + PyO3 同步重编 + 构建一致性与全量 pytest
(cd rust/cadpeek_rs && cargo +1.98.0 build --release --no-default-features --features cli --bin maiyulao-cad)
RUSTUP_TOOLCHAIN=1.98.0 VIRTUAL_ENV="$PWD/.venv" .venv/bin/maturin develop --release
.venv/bin/pytest -q -rs tests/

# 4. 全栈真评测（L1 + L2 ODA Oracle + T4 四字段 + T5 面积/线长 + T6 合成 Diff + 真 L3 60+ QA + 蜕变不变量 + ±30% 敏感度扫描）
.venv/bin/python scripts/eval/ci_gate.py
.venv/bin/python scripts/eval/t4_titleblock_eval.py
.venv/bin/python scripts/eval/t5_quantities_eval.py
.venv/bin/python scripts/eval/t6_diff_eval.py
.venv/bin/python scripts/eval/l3_agent_qa_eval.py
.venv/bin/python scripts/eval/four_split_report.py
```

| 验收维度 | 当前 `HEAD @ 86549b0` 实测现状 | R1（`P0 → P2`）硬过线标准 |
|---|---|---|
| **评测基线新鲜度** | `baseline.json` 停在 `v10.0.1`（`12b1bac`） | 绑定最终 `HEAD` commit，T1–T6 + L1–L3 + Invariants 全量入库 |
| **`dev` 标题候选召回 & 真消融** | 静默退化至 `82.58%`；双开关分裂（`0.76pp` vs `18.94pp`） | 基线召回 **`>= 95.0%`**；双开关 `100%` 同输出；真消融跌落 **`<= 10.0pp`** |
| **`T4 / T5 / T6 / 真 L3`** | T4 仅弱近似；T5 面积未入总表；T6 与真 L3 为 `0` | T4 四字段 `P >= 0.95`；T5 跨动词面积分裂 `0`；T6 `P/R >= 0.95`；真 L3 `60+` 题 `>= 95%` |
| **内核↔Domain 边界** | 5 处未登记词表/反向 `domains::` 调用，0 自动检查 | 内核 `domains::` 调用 **`== 0`**，非白名单 CJK/厂商词 **`== 0`**（CI 硬拦） |
| **Release 二进制体积** | `25.50 MB`（`24.32 MiB`），CI 不查 | **`<= 21.0 MB`（CI 硬上限 `<= 23.0 MiB`）**，保留 `catch_unwind` 安全隔离 |
| **多渠道版本号一致性** | 17 文件分裂为 `11.1.0 / 11.0.1 / 11.0.0` | `sync_versions.py --check` 纳入 CI，Tier A 13 文件与 Tier B 4 文件 100% 受控对齐 |
| **假接线清零** | `command_spec` 0 调用；双 Trait 0 生产实现；`v7_bridge` 硬编码 `0.0/false` | `cli_schema` + `mcp_stdio` 删重 `>1,500` 行并过 Clap 反射对拍；4 Enabler + 3 Domain 真实现 Trait；8 类反问与规则包全通 |
| **IR 与 `INSERT` 收敛（P2）** | 3 套 IR + 22 文件 89 处 `EntityType::Insert`；`lib.rs` `18,727` 行 | 物理拆出 `cad-kernel`；唯一 `CanonicalScene`；生产态 `Insert` 展开仅 **`1` 个文件**；`lib.rs <= 6,000` 行（净删 `>= 6,500` 行） |
