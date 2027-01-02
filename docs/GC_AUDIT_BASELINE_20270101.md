# GC Audit Baseline — 2027-01-01

> **Status:** active · **Owner:** @daugf2527 · **Last verified:** 2027-01-01 · **Applies to:** v14.0.0

> 由 `scripts/audit/gc_scan.py` 对当前 `main` 的只读扫描生成，是 [`GC_AUDIT_CONTRACT.md`](GC_AUDIT_CONTRACT.md) 的首个基线。
> 本文件只记录事实与候选信号，不是已验证的重构方案；任何清理 PR 仍须按合同逐项取证。

## 1. 扫描范围（Measured Scope）

- HEAD：`208f530cfca15b45c034196efe2d30a3cc33e63c`（rebase 到 `origin/main` `7a332b9616` 后本分支的 HEAD；扫描的 Rust 源码与 `origin/main` 逐字相同，提交时间 2027-01-01 06:04 UTC）
- 命令：`python3 scripts/audit/gc_scan.py --json-out gc_scan.json --md-out gc_scan.md`（全部默认参数）
- 参数：回看 14 天（锚点 = HEAD 提交时间）；巨型文件阈值非测试 LOC ≥ 3000；Jaccard ≥ 0.6 或包含率 ≥ 0.6667（且共享 ≥ 2 个 token、至少 1 个非泛词）；泛词 = 出现在 > 1% 函数名中的 token
- 语料：`rust/**/*.rs` 非测试源文件 502 个，非测试 LOC 289,235，非测试 `fn` 声明 9,427 个；测试函数 3,607 个（只用于生成回归命令）
- 历史深度：扫描环境是**浅克隆**，可见历史最早只到 2026-12-28 04:13 UTC，不足 14 天；Signal A 的 commits 计数只覆盖这段可见历史（嫁接边界提交已按“无父提交”剔除）。每周工作流用 `fetch-depth: 0` 拿完整历史，数字可能更高，但计分方法不变。
- Signal B：扫描环境无外网、未安装 `jscpd`，本基线为结构化 `skipped`（`jscpd not found on PATH`）；精确克隆数据以首次每周运行的 artifact 为准，**本文件不引用任何未实测的克隆比例**。
- 耗时：约 25 s（单进程 Python 3.14，含 git log 与全量 Rust 词法扫描）；同一 HEAD 两次运行 JSON 逐字节相同。

## 2. 巨型文件（非测试 LOC，已剔除 `#[cfg(test)]` 项）

| file | non-test LOC |
|---|---:|
| `rust/cadpeek_rs/src/rich_ir/normalize.rs` | 7,576 |
| `rust/cadpeek_rs/src/batch_frames.rs` | 5,717 |
| `rust/cadpeek_rs/src/topology.rs` | 4,365 |
| `rust/cadpeek_rs/src/render.rs` | 4,322 |
| `rust/plugins/domains/aec_rooms.rs` | 4,229 |
| `rust/cadpeek_rs/src/bin/cadpeek_rs.rs` | 3,482 |
| `rust/crates/cad-scene-ir/src/scene_ir/area_engine.rs` | 3,339 |
| `rust/cadpeek_rs/src/pdf_ingest.rs` | 3,254 |
| `rust/cadpeek_rs/src/cad_protocol.rs` | 3,239 |
| `rust/cadpeek_rs/src/command_dispatch.rs` | 3,106 |
| `rust/cadpeek_rs/src/tiles.rs` | 3,056 |
| `rust/crates/cad-scene-ir/src/geometry_core.rs` | 3,042 |

> 非测试 LOC 按非空行计、剔除 `#[cfg(test)]` 项与注释/字面量不影响行数；因此比 `wc -l` 小（例如 `normalize.rs` 物理 9,160 行 → 非测试 7,576 行）。

## 3. Signal A — Heat × Size（Top 15）

| # | file | commits | non-test LOC | score |
|---|---|---:|---:|---:|
| 1 | `rust/cadpeek_rs/src/rich_ir/normalize.rs` | 38 | 7,576 | 287,888 |
| 2 | `rust/cadpeek_rs/src/batch_frames.rs` | 19 | 5,717 | 108,623 |
| 3 | `rust/crates/cad-scene-ir/src/geometry_core.rs` | 30 | 3,042 | 91,260 |
| 4 | `rust/cadpeek_rs/src/bin/cadpeek_rs.rs` | 23 | 3,482 | 80,086 |
| 5 | `rust/cadpeek_rs/src/topology.rs` | 17 | 4,365 | 74,205 |
| 6 | `rust/cadpeek_rs/src/command_dispatch.rs` | 23 | 3,106 | 71,438 |
| 7 | `rust/plugins/domains/aec_rooms.rs` | 16 | 4,229 | 67,664 |
| 8 | `rust/cadpeek_rs/src/render.rs` | 15 | 4,322 | 64,830 |
| 9 | `rust/cadpeek_rs/src/compiler_host/mod.rs` | 35 | 1,718 | 60,130 |
| 10 | `rust/cadpeek_rs/src/compiler_host/decompiler.rs` | 24 | 2,375 | 57,000 |
| 11 | `rust/cadpeek_rs/src/pdf_export.rs` | 20 | 2,797 | 55,940 |
| 12 | `rust/cadpeek_rs/src/pdf_ingest.rs` | 14 | 3,254 | 45,556 |
| 13 | `rust/crates/cad-scene-ir/src/scene_ir/model_vp_cache.rs` | 18 | 2,425 | 43,650 |
| 14 | `rust/crates/cad-scene-ir/src/scene_ir/leaf_visit.rs` | 20 | 1,515 | 30,300 |
| 15 | `rust/crates/cad-scene-ir/src/scene_ir.rs` | 15 | 1,865 | 27,975 |

## 4. Signal B — Exact Clones

- 状态：`skipped` — jscpd not found on PATH
- 首次 `GC Audit (read-only)` 周跑会以 `jscpd@5.5.0 --min-lines 20 --min-tokens 120 --format rust` 填充本节；届时在下一份基线里记录克隆数与 Top 克隆。

## 5. Signal C — Semantic Near-Duplicate Function Names（Top 15 簇）

| # | hub | size | files | mean sim | est. removable LOC | evidence（前 4 个成员） |
|---|---|---:|---:|---:|---:|---|
| 1 | `extract_native_table_title_block_with_aliases` | 11 | 7 | 0.6915 | 1627 | `extract_spanning_title` `rust/cadpeek_rs/src/advanced_tables.rs:657`<br>`extract_protocol_title_block` `rust/cadpeek_rs/src/cad_protocol.rs:857`<br>`extract_native_table_title_block` `rust/cadpeek_rs/src/cad_protocol.rs:1402`<br>`extract_native_table_title_block_with_aliases` `rust/cadpeek_rs/src/cad_protocol.rs:1411` |
| 2 | `decode_cipher_0c13` | 12 | 2 | 0.6 | 688 | `decode_cipher_0c13` `rust/plugins/domains/tarch_binary.rs:645`<br>`decode_0c13_hvacdim` `rust/plugins/domains/tarch_tch.rs:1327`<br>`decode_0c13_rupture` `rust/plugins/domains/tarch_tch.rs:1417`<br>`decode_0c13_hvacduct` `rust/plugins/domains/tarch_tch.rs:1445` |
| 3 | `emit_planar_polyline` | 12 | 9 | 0.7091 | 510 | `emit_planar_polyline_js` `rust/cadpeek_rs/src/compiler_host/decompiler.rs:609`<br>`emit_polyline_pts` `rust/cadpeek_rs/src/draw_binary.rs:438`<br>`emit_scene_polyline_segments` `rust/cadpeek_rs/src/elicitation_eval.rs:857`<br>`emit_polyline` `rust/cadpeek_rs/src/pdf_export.rs:1053` |
| 4 | `emit_raster_quad` | 10 | 6 | 0.7333 | 485 | `emit_raster_quad` `rust/cadpeek_rs/src/pdf_export.rs:1088`<br>`draw_raster_quad` `rust/cadpeek_rs/src/render.rs:2279`<br>`execute_raster_emit` `rust/cadpeek_rs/src/render.rs:4359`<br>`emit_raster_quad` `rust/cadpeek_rs/src/render_vello.rs:967` |
| 5 | `emit_all` | 4 | 4 | 1.0 | 316 | `emit_all` `rust/cadpeek_rs/src/draw_binary.rs:649`<br>`emit_all` `rust/cadpeek_rs/src/pdf_export.rs:1244`<br>`emit_all` `rust/cadpeek_rs/src/render.rs:3342`<br>`emit_all` `rust/cadpeek_rs/src/svg_labels.rs:1690` |
| 6 | `decode_legacy_mep` | 12 | 10 | 0.6 | 514 | `decode_legacy_bytes` `rust/crates/cad-scene-ir/src/decode_ctx.rs:238`<br>`intern_legacy_tarch_mep_eq` `rust/crates/cad-scene-ir/src/protocol.rs:450`<br>`decode_legacy_wall` `rust/plugins/domains/tarch_legacy.rs:810`<br>`decode_legacy_opening` `rust/plugins/domains/tarch_legacy.rs:877` |
| 7 | `query_all_layouts` | 12 | 7 | 0.6 | 491 | `emit_inspect_all_layouts_cli` `rust/cadpeek_rs/src/bin/cadpeek_rs.rs:1348`<br>`inspect_all_layouts_parts_raw` `rust/cadpeek_rs/src/command_dispatch.rs:560`<br>`inspect_all_layouts_with_frames_and_pack` `rust/cadpeek_rs/src/command_dispatch.rs:646`<br>`inspect_all_layouts_streaming_envelope` `rust/cadpeek_rs/src/command_dispatch.rs:671` |
| 8 | `call_render_in_process` | 7 | 2 | 0.6 | 454 | `call_inspect_in_process` `rust/cadpeek_rs/src/compiler_host/mod.rs:1173`<br>`call_query_in_process` `rust/cadpeek_rs/src/compiler_host/mod.rs:1265`<br>`call_measure_in_process` `rust/cadpeek_rs/src/compiler_host/mod.rs:1518`<br>`call_audit_in_process` `rust/cadpeek_rs/src/compiler_host/mod.rs:1664` |
| 9 | `emit_stroke_segments` | 8 | 7 | 0.7714 | 353 | `emit_segments` `rust/cadpeek_rs/src/draw_binary.rs:507`<br>`emit_region_clipped_stroke` `rust/cadpeek_rs/src/pdf_ingest.rs:1457`<br>`emit_stroke` `rust/cadpeek_rs/src/pdf_ingest.rs:1498`<br>`stroke_segments` `rust/cadpeek_rs/src/render.rs:2042` |
| 10 | `execute_pdf_import_cmd` | 11 | 4 | 0.63 | 428 | `execute_batch_cmd` `rust/cadpeek_rs/src/bin/cadpeek_rs.rs:1617`<br>`execute_stats_cmd` `rust/cadpeek_rs/src/bin/cadpeek_rs.rs:1683`<br>`execute_loops_cmd` `rust/cadpeek_rs/src/bin/cadpeek_rs.rs:1718`<br>`execute_crop_cmd` `rust/cadpeek_rs/src/bin/cadpeek_rs.rs:1748` |
| 11 | `extract_closed_loops_in_scene_with_all_opts` | 12 | 4 | 0.7677 | 347 | `stats_impl_with_all_opts` `rust/cadpeek_rs/src/measure_search.rs:668`<br>`compute_closed_loops_with_all_opts` `rust/crates/cad-scene-ir/src/scene_ir/area_engine.rs:1693`<br>`compute_closed_loops_with_all_opts_budgeted` `rust/crates/cad-scene-ir/src/scene_ir/area_engine.rs:2761`<br>`extract_closed_loops_in_scene` `rust/crates/cad-scene-ir/src/scene_ir/area_engine.rs:3489` |
| 12 | `read_legacy_drawing_index` | 9 | 6 | 0.6281 | 408 | `read_dst_index` `rust/cadpeek_rs/src/project_audit.rs:172`<br>`read_legacy_drawing_index` `rust/plugins/domains/tarch_legacy_annot.rs:227`<br>`read_legacy_dimension` `rust/plugins/domains/tarch_legacy_col_dim.rs:338`<br>`read_legacy_multileader` `rust/plugins/domains/tarch_legacy_mleader.rs:280` |
| 13 | `read_tch_space` | 12 | 2 | 0.6 | 401 | `read_tch_space` `rust/plugins/domains/tarch_space.rs:113`<br>`read_tch_wall` `rust/plugins/domains/tarch_tch.rs:572`<br>`read_tch_opening_0c13` `rust/plugins/domains/tarch_tch.rs:629`<br>`read_tch_opening` `rust/plugins/domains/tarch_tch.rs:679` |
| 14 | `split_frames_export_impl` | 10 | 2 | 0.7333 | 322 | `split_frames_export_rs` `rust/cadpeek_rs/src/batch_frames.rs:3251`<br>`split_frames_export_with_shx_rs` `rust/cadpeek_rs/src/batch_frames.rs:3281`<br>`split_frames_export_with_opts` `rust/cadpeek_rs/src/batch_frames.rs:3320`<br>`finalize_split_frames_manifest` `rust/cadpeek_rs/src/batch_frames.rs:3468` |
| 15 | `compute_geom_bbox` | 12 | 7 | 0.6545 | 329 | `compute_scene_quick_bbox` `rust/cadpeek_rs/src/elicitation_eval.rs:480`<br>`raw_geom_bbox` `rust/cadpeek_rs/src/pdf_ingest.rs:790`<br>`compute_robust_bbox_for_doc` `rust/cadpeek_rs/src/render.rs:3696`<br>`compute_smart_bbox_details_for_inspect` `rust/cadpeek_rs/src/rich_ir/normalize.rs:980` |

> `est. removable LOC` = 簇内函数体总行数 − 最长实现，是**上界**（假设只保留一份实现），不是承诺的删除量。完整成员列表见 JSON artifact。

### 5.1 人工分诊（抽查函数签名，未改代码）

| 簇 | 判断 | 依据 |
|---|---|---|
| #11 `extract_closed_loops_in_scene*` | **强信号** | `area_engine.rs` 里 `extract_closed_loops_in_scene` / `_opts` / `_with_gap_tol` / `_with_all_opts` 四个 `pub fn` 签名前 4 个参数完全相同，是典型的“选项阶梯”包装层，可收敛为一个入口 + 调用点改参，净删行。 |
| #5 `emit_all` ×4 后端 | **部分真阳性** | `draw_binary.rs` 与 `svg_labels.rs` 的 `emit_all` 都以同一段 `ThemeMode::Dark → (0,0,0) / (255,255,255)` 背景色分支开头再遍历 primitives；`pdf_export.rs` 背景色不同、`render.rs` 只有 3 行。可删的是重复的背景色分支，不是整个函数。 |
| #4 `emit_raster_quad` | **待取证** | `pdf_export` / `render_vello` / `svg_labels` 三个后端同名方法都消费同一 `RasterQuadSpec` + `DecodedRasterImage`；需要逐行 diff 函数体确认共享的矩阵/裁剪计算是否重复。 |
| #8 `call_*_in_process` | **待取证** | `compiler_host/mod.rs` 6 个同构分发函数 + `render_call.rs` 1 个；先看参数解析与错误映射是否逐字重复。 |
| #2 `decode_0c13_*`、#13 `read_tch_*` | **假阳性** | 前缀相同但分别解码不同 TArch 记录类型，名字相似不代表逻辑重复；Auditor 不应提名。 |

### 5.2 指定案例复现：`block_child_layer_effect` / `child_layer_effect` / `block_child_shown`

这三个名字是同一个“块子实体层可见性”helper 在不同分支上的三种写法：

| 名字 | 位置 | 来源 |
|---|---|---|
| `block_child_layer_effect` | `rust/crates/cad-scene-ir/src/geometry_core.rs:1509` @ `6f57e38c68` | 历史提交（不在当前 `main` 祖先链上） |
| `child_layer_effect` | `rust/crates/cad-scene-ir/src/geometry_core.rs:1511` @ `d217983d8e` | 未合入的 `fix(extents)` 分支（Carries #1538） |
| `block_child_shown` | `rust/crates/cad-scene-ir/src/geometry_core.rs:1610` @ `main` | 当前主线 |

把三个定义喂给 `cluster_near_duplicates`，得到一个以 `block_child_layer_effect` 为中心的簇：`child_layer_effect` 相似度 0.9（Jaccard 3/4 = 0.75，包含率 1.0 × 0.9），`block_child_shown` 相似度 0.6（共享 `block`/`child`，覆盖较短名字 2/3）。`tests/test_gc_scan.py::TestSemanticClusters::test_block_child_helpers_cluster_together` 用同名夹具锁住这一行为。

在当前 `main` 上，`block_child_shown` 与 `block_entity_shown`、`topology/hidden_frame.rs:58` 的 `block_child_frame` 成簇（排名靠后，因为函数体都短）。风险提示：`d217983d8e` 分支若合入，会把主线 `block_child_shown` 改名为 `child_layer_effect`，与其他 PR 中的调用点产生命名漂移，建议合并前由评审统一名字。

**已知漏检（Unfixed / Debt）**：`rust/cadpeek_rs/src/drawing/session.rs:133` 的 `layer_effect_for_extents` 做的是同一类层继承判断，但与 `block_child_shown` 没有共享 token，名字信号抓不到；这类语义重复需要 Auditor 结合 `find_references` / 调用图人工补充。

## 6. Top-3 GC Candidates（扫描器原样输出，4 字段模板）

> 扫描器按“触达热点文件优先、其次簇得分”排序；`behavior_invariant_check` 保留 `TODO(auditor)` 占位，提名前必须由 Auditor 填成可验证的不变量，`validate_candidate(..., allow_placeholders=False)` 会拒绝占位符。

### 1. 合并近重复 helper：emit_planar_polyline_js / emit_polyline_pts / emit_scene_polyline_segments / emit_polyline

- **source**: `semantic_near_duplicate`
- **evidence**: `rust/cadpeek_rs/src/compiler_host/decompiler.rs:609`, `rust/cadpeek_rs/src/draw_binary.rs:438`, `rust/cadpeek_rs/src/elicitation_eval.rs:857`, `rust/cadpeek_rs/src/pdf_export.rs:1053`, `rust/cadpeek_rs/src/pdf_export.rs:1178`, `rust/cadpeek_rs/src/render_vello.rs:1038`, `rust/cadpeek_rs/src/rich_ir/normalize.rs:2113`, `rust/cadpeek_rs/src/rich_ir/normalize.rs:2135`, `rust/cadpeek_rs/src/rich_ir/normalize.rs:4012`, `rust/cadpeek_rs/src/svg_labels.rs:1251`, `rust/cadpeek_rs/src/topology.rs:2917`, `rust/crates/cad-scene-ir/src/scene_ir/web_bridge.rs:707`
- **est_net_deleted_lines**: `-510`（上界估计，必须 ≤ 0）
- **behavior_invariant_check**: TODO(auditor): 写出删除/合并前后必须逐字相等的可观测输出（例如同一 fixture 的 inspect/measure/render JSON 哈希、返回值真值表），并列出会被影响的调用点。
- **regression_test_commands**:
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib banners_placeholders_and_linetype_decorations_stay_out_of_labels`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib compiler_host::decompiler::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib draw_binary::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib elicitation_eval::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib pdf_export::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib render_vello::`
  - `python3 scripts/ci/verify_architecture_gates.py --phase p2`
- **forbidden**: 禁止引入新 trait / framework / generalization；只允许删除、内联、复用既有 helper。

### 2. 合并近重复 helper：emit_raster_quad / draw_raster_quad / execute_raster_emit / emit_raster_quad

- **source**: `semantic_near_duplicate`
- **evidence**: `rust/cadpeek_rs/src/pdf_export.rs:1088`, `rust/cadpeek_rs/src/render.rs:2279`, `rust/cadpeek_rs/src/render.rs:4359`, `rust/cadpeek_rs/src/render_vello.rs:967`, `rust/cadpeek_rs/src/rich_ir/normalize.rs:2257`, `rust/cadpeek_rs/src/rich_ir/normalize.rs:2377`, `rust/cadpeek_rs/src/rich_ir/normalize.rs:2403`, `rust/cadpeek_rs/src/rich_ir/raster_vpclip.rs:149`, `rust/cadpeek_rs/src/rich_ir/raster_vpclip.rs:161`, `rust/cadpeek_rs/src/svg_labels.rs:1921`
- **est_net_deleted_lines**: `-485`（上界估计，必须 ≤ 0）
- **behavior_invariant_check**: TODO(auditor): 写出删除/合并前后必须逐字相等的可观测输出（例如同一 fixture 的 inspect/measure/render JSON 哈希、返回值真值表），并列出会被影响的调用点。
- **regression_test_commands**:
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib an_image_that_names_no_page_in_memory_gets_the_placeholder`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib test_build_raster_quad_spec_with_imagedef_and_clip`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib the_image_of_a_pdf_page_is_drawn_from_memory_at_its_place`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib pdf_export::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib render::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib render_vello::`
  - `python3 scripts/ci/verify_architecture_gates.py --phase p2`
- **forbidden**: 禁止引入新 trait / framework / generalization；只允许删除、内联、复用既有 helper。

### 3. 合并近重复 helper：emit_segments / emit_region_clipped_stroke / emit_stroke / stroke_segments

- **source**: `semantic_near_duplicate`
- **evidence**: `rust/cadpeek_rs/src/draw_binary.rs:507`, `rust/cadpeek_rs/src/pdf_ingest.rs:1457`, `rust/cadpeek_rs/src/pdf_ingest.rs:1498`, `rust/cadpeek_rs/src/render.rs:2042`, `rust/cadpeek_rs/src/render_vello.rs:779`, `rust/cadpeek_rs/src/rich_ir/normalize.rs:3961`, `rust/cadpeek_rs/src/rich_ir/normalize/thin_segments.rs:39`, `rust/cadpeek_rs/src/svg_labels.rs:1340`
- **est_net_deleted_lines**: `-353`（上界估计，必须 ≤ 0）
- **behavior_invariant_check**: TODO(auditor): 写出删除/合并前后必须逐字相等的可观测输出（例如同一 fixture 的 inspect/measure/render JSON 哈希、返回值真值表），并列出会被影响的调用点。
- **regression_test_commands**:
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib draw_binary::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib pdf_ingest::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib render::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib render_vello::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib rich_ir::normalize::`
  - `cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli --lib rich_ir::normalize::thin_segments::`
  - `python3 scripts/ci/verify_architecture_gates.py --phase p2`
- **forbidden**: 禁止引入新 trait / framework / generalization；只允许删除、内联、复用既有 helper。

## 7. 棘轮起点（Ratchet Floor）

后续每个合入的清理 PR 都要在新的 `docs/GC_AUDIT_BASELINE_<YYYYMMDD>.md` 中相对下表只降不升：

| 指标 | 2027-01-01 基线 |
|---|---:|
| 非测试 LOC（`rust/**/*.rs`） | 289,235 |
| 巨型文件数（非测试 LOC ≥ 3000） | 12 |
| 最大单文件非测试 LOC | 7,576（`rust/cadpeek_rs/src/rich_ir/normalize.rs`） |
| Signal C Top-15 簇的 est. removable LOC 合计 | 7,673 |
| Signal C 阈值 | Jaccard ≥ 0.6，包含率 ≥ 0.6667 |
| Signal B 克隆数 | 未测（首次周跑补齐） |

## 8. 复现

```bash
git fetch origin main && git checkout --detach origin/main   # 需要完整历史才能复现 Signal A 的完整窗口
python3 scripts/audit/gc_scan.py --json-out /tmp/gc_scan.json --md-out /tmp/gc_scan.md
python3 -m unittest tests/test_gc_scan.py
```
