# B11 目录索引分批写入

2026-12-12 起 `batch_frames::catalog_impl` 直接消费已按相对路径排序的入选列表。普通图按目录线程池的实际工作线程数分批处理。每批最多 4 张，线程池创建失败时退到串行。到达 10 MiB 及以上的图时，先写完前面的记录，再在目录线程池外获取大图许可，单独处理。保持项目图和目录索引的输入、次序及 1 起始序号一致。

每批搜索记录按序写入同目录临时 JSONL 后释放，主索引由 `serde_json::to_writer_pretty` 直接写入缓冲文件。仍会保存文件清单、目录条目和项目图所需的图页摘要，内存随这些摘要增长。单图展开的内存峰值另计。

JSONL、CSV、JSON 全部准备好并检查取消状态后，按上述顺序逐个替换，最后发布主索引。单进程中同一输出目录的发布串行化。各文件替换分别具有原子性，跨进程同时写入、异常断电和中途重命名失败仍可能形成版本混合。

## 首轮验证

Linux debug CLI，本次改动前后分别使用 `8dacd28f61fa1ffe` 和 `5eb273b7751d6a79` 构建。D01 通过，单图限制得到 1/1/1，递归目录得到 15 个文件、14 张图页与 1 个解析失败。另用 160 份长文本 DXF，在排序中间插入一个空文件和一份超过 10 MiB 的 DXF。两工作线程实测 162 条记录，161 成功、1 失败，8,694,670 字节 JSONL 以及 CSV 逐字节一致，主索引移除生成时间后和项目图摘要均一致。单轮峰值 RSS 从 92,096 KiB 到 85,460 KiB，耗时从 5.27 秒到 6.93 秒。此轮含大图且与编译并行，不能据此推断普遍加速。

## 第六阶段 · 目录三文件代次与清单校验（2026-12-12）

- `batch_frames.rs` 新增 `CatalogFileChecksum`（`bytes` + 流式 `xxh3_128`）与 `CatalogIntegrityManifest`（`generation_id`、`build_id`、`catalog_search_jsonl`、`catalog_summary_csv`）。
- 写出顺序固定为：`catalog_search.jsonl` → `catalog_summary.csv` → 计算两文件 128 位 XXH3 校验与唯一 `generation_id` → 写入 `catalog.json`（含 `manifest`）→ 按 `jsonl -> csv -> json` 顺序原子 `persist`，同时在 `BatchCatalogOutcome` 返回 `generation_id` 与 `manifest`。
- `search_catalog_rs`（经 `verify_catalog_integrity`）在读取含 `manifest` 的目录索引前强制核对 `catalog_search.jsonl` 与 `catalog_summary.csv` 的字节数与 `xxh3_128`，一旦检测到跨进程混写、部分替换或等长篡改立即返回 `CatalogIntegrityError`，兼容无 `catalog.json` 的独立 `.jsonl` 历史路径。
- 验证：Rust 单测 `test_catalog_three_file_manifest_detects_cross_process_mix`、`test_catalog_corrupt_multibyte_manifest_returns_error_without_panic`、`test_catalog_open_verified_jsonl_holds_verified_inode_against_atomic_replace`、`test_catalog_verified_snapshot_immune_to_in_place_overwrite` 与 CLI 端到端测试 [tests/test_catalog_manifest_and_outputs_phase6.py](../../tests/test_catalog_manifest_and_outputs_phase6.py)、[tests/test_review_hardening_regressions.py](../../tests/test_review_hardening_regressions.py)。
- **质量审查加固**：`open_verified_catalog_source` 对 `<= 64 MiB` 索引在预算保护下一次性读入并校验为不可变内存快照（彻底免疫原子替换与同 inode 原地改写），对 `> 64 MiB` 索引经 `VerifyingStreamReader` 在扫描结束时复核实际消费字节的 XXH3-128；反序列化后强制校验 `xxh3_128` 为 32 位 ASCII 十六进制字符并按字符边界截断摘要，杜绝损坏多字节 UTF-8 清单触发 Rust panic。
