# 第五阶段 · 插件边界、领域解耦与上游复用记录

2026-12-12 · 11.1.0 · 锁定上游 `acadrust` (`bc97a4c3d67b31d44f7cf072cb38ef5ee0657484`) / `kurbo 0.13.1` / `i_overlay 9.3` / `krilla 0.8.2` / `lopdf 0.38.0` / `rstar 0.14` / `calamine 0.40`

## 一、`doc_loader` 与 `v7_bridge` 领域解耦

- **`doc_loader.rs`**：移除 `use crate::domains` 及对 `domains::tarch::scan_tarch_header_markers` / `is_tarch_class_name` 的直接反向调用，改为在 `doc_loader.rs` 定义纯内核钩子 `DocProbeDomainHooks` + `register_doc_probe_domain_hooks`，由 `lib.rs::ensure_domain_hooks_registered()` 在启动时统一注入。
- **`v7_bridge.rs`**：移除生产代码中对 `doc.classes` 硬编码 `TCH_` / `AEC_` / `AECC_` 前缀的过滤，改用 `cad_enablers::default_enabler_registry().lookup(&c.dxf_name, &c.cpp_class_name)` 判定。
- **物理门禁升级**：`scripts/ci/verify_architecture_gates.py` 将 `doc_loader.rs` 纳入 `PURE_KERNEL_NO_DOMAINS`，将 `v7_bridge.rs` 纳入 `STRICT_ZERO_VENDOR_KERNEL`；P2 门禁 **0 violations** 通过。

## 二、`CustomObjectEnabler` 插件边界加固（TArch / AcadArch / Civil3D / Map3D）

1. **确定性优先级与重叠显式报告**：
   - `cad_plugin_api::EnablerRegistry` 新增 `lookup_all()`，并在 `BatchDecodeRecord` 增加 `matched_enabler_ids`。当多个 enabler 同时命中同一实体时，按固定注册顺序（`enabler-tarch` → `enabler-acad-arch` → `enabler-civil3d` → `enabler-map3d`）取首位生效，同时在 `overlap_enablers` 与 `warnings` 明确上报重叠冲突与胜出原因。
   - `AcadArchEnabler` 保持对 `AECC_*` / `AeccDb*` 的显式排他，避免上游 `acadrust::classes::arch::is_architecture_name`（检查 `AEC` 前缀）误劫持 Civil 3D 实体。
   - 非 Map 3D 实体同时挂载 Map 3D `ObjectData` 时，将其记录保留到 `semantic_props["map3d_object_data"]` 并在 `overlap_enablers` 中记录 `"enabler-map3d"`，不再静默丢弃。
2. **来源溯源、可用图元与无原生图元诊断**：
   - `DecodedCustomEntitySample` 增补 `source`（`extended_arch` / `extended_proxy` / `extended_registered_class` / `unknown_entity` / `object_data_attachment`）、`geometry_status`（`native_decoded` / `proxy_graphics_only` / `metadata_only`）、`usable_primitives`、`has_proxy_graphics`、`overlap_enablers`、`warnings`。
   - `decode_document_custom_entities` 经上游 `CheckedProxyGraphics::decode_checked` 提取真实可绘制代理图元，**显式排除 `ProxyGraphicCommand::Extents`（代理占位外框）**，使仅含外框的代理实体如实报告 `geometry_status = "metadata_only"`、`usable_primitives = 0` 并输出诊断警告。
   - 四个 enabler 在既无原生解码几何也无可用代理图元时一律发出 `metadata_only` 警告（修复原 `AcadArch`/`Civil3D`/`Map3D` 硬编码空 `warnings` 的问题）。
3. **无匹配实体不再静默吞掉**：
   - `DocumentEnablersReport` 新增 `unmatched_total` 与 `unmatched_samples`（含 `handle`、`dxf_name`、`cpp_class_name`、`source`、`has_proxy_graphics`、`usable_primitives`、`warnings`）；`v7_bridge.rs` 在 `matched_total > 0 || unmatched_total > 0` 时即对外输出 `custom_object_enablers`。
4. **代理外框不得直接计净面积**：
   - 核实 `scene_ir::compute_closed_loops_with_all_opts` 仅采纳原生闭合/开放几何类型，并补充 Rust 单元测试 `test_phase5_proxy_extents_and_proxy_polygon_never_contribute_net_area` 与 CLI 端到端测试 [test_enablers_and_decoupling_phase5.py](../../tests/test_enablers_and_decoupling_phase5.py)，覆盖仅 `Extents` 占位外框、带闭合 AcGi `Polygon` 的代理实体、`TCH_WALL` 自定义实体及混合原生闭合矩形场景，验证 `measure`、`measure --loops`、`audit` 三入口净面积零污染。

## 三、上游锁定版本核对与重复逻辑收敛清单

### 本轮已收敛/删除的重复逻辑

| 位置 | 原重复实现 | 收敛方式 |
|---|---|---|
| `cad-enablers/src/enablers_impl.rs` | `AcadArchEnabler` / `Civil3dEnabler` 手写字符串子串匹配 `arch_kind` / `civil_kind` | 优先委托上游 `acadrust::classes::arch::kind_of` 与 `civil::kind_of`，仅未收录类走回退 |
| `cadpeek_rs/src/domains/tarch.rs` | 独立手写 `is_tarch_class_name` 与 `$INSUNITS` 换算表 `mm_to_doc_scale` | 分别委托 `cad_enablers::is_tarch_class_name` 与 `cad_plugin_api::rule_pack::unit_conversion_from_insunits` |
| `cadpeek_rs/src/v7_bridge.rs` | `doc.classes` 硬编码 `TCH_`/`AEC_`/`AECC_` 字符串过滤 | 委托 `cad_enablers::default_enabler_registry().lookup` |
| `cadpeek_rs/src/scene_ir.rs` | 重复定义 `pub fn ocs_xy`（与 `geometry_core.rs` 重复） | 委托 `crate::ocs_xy` |

### 已由上游完全接管的能力（无需再手写）

- **CTB / STB 样式表**：`ctb.rs` 委托 `acadrust::plot_style::PlotStyleTable`（前加 16 MiB zlib 炸弹预检）。
- **SHX Shapes 1.0/1.1 & Unifont 1.0**：`shx_font.rs` 委托 `acadrust::shx::ShxFont`。
- **DST 图集与 LAS 图层状态**：`cad-standards` 委托 `acadrust::sheet_set::SheetSetDatabase` 与 `acadrust::layer_state`。
- **Proxy AcGi 二进制流**：`fidelity_ext.rs` 与 `cad-enablers` 均委托 `acadrust::entities::proxy_graphics::CheckedProxyGraphics`。
- **OLE CFB / XLSX / XLS 表格**：`advanced_tables.rs` 委托 `acadrust::compound_file` + `calamine` + `zip` + `quick-xml`。
- **DIESEL / Field / Audit / Smart Count / Vertical Classes**：`cad-enablers` 委托 `acadrust::{fields, audit, count, classes::{arch, civil, map3d}}`。

### 经核实保留的手写实现（上游缺口、对照用例与替换条件）

| 模块 | 保留范围 | 上游缺口（锁定版本核实） | 对照用例 | 替换条件 |
|---|---|---|---|---|
| `shx_font.rs` | BigFont 1.0（GBK/HZTXT 双字节大字体） | `acadrust bc97a4c` `src/shx.rs:13-17` 官方注释明确声明 BigFont 布局与顺时针分数弧未经真实 Autodesk 字体样本验证 | `shx_font` 24 项单测及中文工程图字体渲染 | 上游 `acadrust::shx` 用真实 GBK BigFont 样本验证双字节码表与分数弧方向后切换 |
| `cad-kernel/src/curves.rs` | 齐次 de Boor 分段 NURBS 转 Bézier | `acadrust` 分段 NURBS 接口为私有，公开 `flatten` 仅等参数采样；已最大限度复用锁定版 `kurbo 0.13.1` 求长/极值/展平 | `cad-kernel` 13 项测试、G01–G09、568 图 131,050 条样条零失败 | 上游公开自适应分段 NURBS 求值与断点切分 API 后替换 |
| `batch_frames/csv_export.rs` | 统计表与目录统一 CSV 写出 | 离线锁文件无 `csv` / `csv-core` crate | `csv_export` 单测 + `tests/test_csv_export.py`（Python 标准库 `csv` 独立校验） | 允许向 `Cargo.toml` 引入 `csv` 依赖且验证 BOM/CRLF/单独 CR 兼容后替换 |
