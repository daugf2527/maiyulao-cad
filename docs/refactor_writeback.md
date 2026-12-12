# C10 批注写回与数据保真

2026-12-12 第二阶段已完成 XDATA 1005 最小样本追踪、上游实现核对、全链路 `--strict-lossless` 无损契约以及三条格式路径全项验收。

## 一、XDATA 1005（`0x54B -> 0`）根因与保真策略

- **实测定位**：`title_block-iso.dwg` 匿名动态块 `*U1`（`0x20A8`）中的实体 `0x2103` 带有 `AcDbBlockRepETag` XDATA `[Integer16(1), Integer32(88), Handle(0x54B)]`。通过 `acadrust::DwgReader::read_with_stats()` 核实，源图共 501 条记录（492 解码 + 9 归并、0 跳过、0 错误），但句柄 `0x54B` 在源图实体、对象、块记录与全部符号表中均不存在（同块相邻实体 `0x20FE..0x2108` 的 `AcDbBlockRepETag` 均指向自身，仅 `0x2103` 残留源图悬空句柄）。
- **活跃句柄 vs 悬空句柄**：
  - 源图全部 **350/351** 个活跃 `1005` 句柄（实体、图层、块记录、对象、内联 `ATTRIB`）在 `DXF->DXF`、`DWG->DWG`、`DWG->DXF` 三条路径与二次写回中均 **100% 保留**。
  - 上游 `acadrust::DxfWriter::write_xdata()`（`section_writer.rs`）按 `valid_handles` 将不在导出句柄集中的 `1005` 句柄归零为 `0`（避免 AutoCAD / BricsCAD DXF `AUDIT` 报 `XData Handle Unknown Null` 且不破坏位置索引）；`DwgWriter` 直接写出 8 字节大端句柄，因此 `.dwg -> .dwg` 可无损保留 `0x54B`。
- **回读分类与严格无损契约**：
  - `writeback_differences` 已覆盖版本、`$INSUNITS`、布局、图层名称及属性（冻结/关闭/锁定/可打印/颜色/透明度）、`APPID`、`DIMSTYLE`、块与 XREF、非缓存数据库对象（排除 `is_unwritten_object`）、实体、实体/`ATTRIB`/对象级 XDATA 与 `DSTYLE` 标注覆盖；对图层 `AcCmTransparency` 的 `0 -> Transparency::OPAQUE(0x020000FF)` 规范化放行并改由 `Layer::transparency` 直接核验；并将 XDATA `1005` 归零细分为 `xdata_dangling_handle_zeroed` 与 `xdata_live_handle_lost`。同时接入 `DxfWriter::proxy_format_substitutions()`。
  - CLI / MCP / PyO3 / `command_spec` 全链路新增 `--strict-lossless`（`strict_lossless`）：任意格式路径（含 DXF）若发生元数据/XDATA/对象/自定义记录损失或版本升级，在落盘前以 `LOSSY_WRITE_REFUSED` 明确拒绝，保留旧目标文件字节完整并清理临时文件。
  - DXF 路径仅在存在非 ASCII 批注或未知版本时将 `< AC1021` 升级至 `AC1027`，ASCII 批注默认保持源版本。

## 二、三条格式路径与逐项验收结论

1. **全项元数据合成回归**（`writeback_xdata_1005_live_handles_and_metadata_across_three_paths`）：覆盖 `DXF->DXF`、`DWG->DWG`、`DWG->DXF` 及二次打开再批注，在 `strict_lossless=true` 下确认源文件字节不变、图层（名称/颜色/冻结/关闭/锁定/不可打印）、`$INSUNITS=6`、布局（`Model` + `Layout1`）、XREF（`xref_path`/`is_xref`/`is_xref_overlay`）、`APPID`、5 类活跃 `1005` 句柄与内联 `ATTRIB` XDATA、`DSTYLE`（`dimlfac=2.5`）全部无损保留。
2. **15 张公开 DWG 四档写回矩阵**（`.dxf`、`.dxf --strict-lossless`、`.dwg`、`.dwg --strict-lossless` + 二次打开，所有 15 份源图 SHA-256 不变）：
   - **11/15 张**（`ACadSharp_geoloc`、`architectural_example-imperial`、`blocks_and_tables_-_metric`、`canteen`、`lineweights`、`map-of-uae`、`mechanical_example-imperial`、`plot_screening_and_fill_patterns`、`sample_AC1018`、`Landscaping_REV1`、`title-block`）：DXF 与 DWG 全路径及二次写回 100% 无损（`degraded=false`, `write_warnings=[]`）。
   - **`sample_AC1014.dwg`、`sample_AC1015.dwg`**：DXF 与严格 DXF 100% 无损（保留原版本）；DWG 写回因上游 `DwgWriter` 在旧版 DWG 省略 `Dictionary`/`XRecord`/`MultiLeaderStyle`/`TableStyle` 等非缓存对象，默认及严格模式均明确返回 `LOSSY_DWG_WRITE_REFUSED` / `LOSSY_WRITE_REFUSED`。
   - **`new-office-layout-with-xref.dwg`**（同目录保持相对 XREF 可解析）：DWG 与严格 DWG（含二次写回）100% 无损；DXF 因上游省略 1 个无 `raw_dxf_codes` 的 `Unknown` 对象（`3364`），默认报告 `objects(1)` 并标记降级，严格 DXF 返回 `LOSSY_WRITE_REFUSED`。
   - **`title_block-iso.dwg`**：DWG 与严格 DWG（含二次写回）100% 无损（保留 `0x54B`）；DXF 默认报告 `xdata_dangling_handle_zeroed(1: entity 2103 AcDbBlockRepETag 0x54B->0)` 并标记降级，严格 DXF（CLI / MCP / PyO3）返回 `LOSSY_WRITE_REFUSED` 且旧目标文件字节完整。
3. **保护性与并发测试**：覆盖取消、损坏/不完整回读、写回期间源文件被改、原目标已存在、8 线程并发写同一目标（4 正常 + 2 取消 + 2 严格拒绝）、CLI 6 进程并发写同一目标、硬链接与软链接指向原图拒绝覆盖；全部无残留 `.cad-review-*` 临时文件。

仍留待第六阶段外部 CAD（AutoCAD / BricsCAD / Accore）互操作复验。
