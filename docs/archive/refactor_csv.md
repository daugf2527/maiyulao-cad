# C11 CSV 输出合并

2026-12-12。CLI 的 `measure --json`、普通 `measure` 和隐藏的 `stats`，以及 MCP 的 `cad_measure`、`cad_stats`，统一调用 [write_stats_csv](../../rust/cadpeek_rs/src/batch_frames/csv_export.rs)。目录索引通过同一个模块写出，复用字段转义。使用标准库 `BufWriter` 逐行写，完成后显式 flush 并检查错误，避免为整张统计表再建立一个 String。输入已由调用者计算，不再扫描文档。

| 文件 | 编码及行尾 | 字段约定 |
|---|---|---|
| blocks.csv | UTF-8 BOM，LF | 块名、数量、动态数量、图层。多个图层以分号连接 |
| layers.csv | UTF-8 BOM，LF | 图层、实体数、总长度、闭合面积。后两项保留三位小数 |
| catalog_summary.csv | UTF-8 BOM，CRLF | 15 列。字段中 CRLF、单独 CR 或 LF 各压成一个空格，保持一张图占一行 |

保留已有统计表转义规则，字段含逗号、引号或 LF 时加双引号，内部双引号加倍。统计表中单独的 CR 不会触发引号包围，保持历史行为。当前未引入新解析器或依赖。对照了 [Rust csv WriterBuilder](https://docs.rs/csv/latest/csv/struct.WriterBuilder.html) 和 [Python 标准库 csv](https://docs.python.org/3/library/csv.html)。本次离线 Cargo 查询和本地源码检查均未找到可用的 csv、csv-core。缓存中的 umya-spreadsheet 2.3.3 写出路径要求建立完整工作簿，按行固定 CRLF，也没有对内部引号加倍。保留单处旧转义并用 Python 标准库独立验收。

## 验收

运行 `cargo +1.98.0 test --manifest-path rust/cadpeek_rs/Cargo.toml --locked --offline --no-default-features --features cli csv`，两项测试通过，覆盖引号、逗号、中文、CRLF、空字段及数字舍入。运行 `MAIYULAO_CAD_BIN=rust/cadpeek_rs/target/debug/maiyulao-cad .venv/bin/pytest -q tests/test_csv_export.py`，公开 sample_AC1018.dwg 的统计和特殊文件名目录测试通过。

Linux 调试构建从 `1772e167cff1-8dacd28f61fa1ffe` 到 `1772e167cff1-5735e3bebd54aff2`，同样输入在两个独立临时目录分别运行上述 5 个统计入口和 1 个目录入口，比较所有相对路径和文件字节。共 11 个文件、2,398 字节，逐字节相同。三类文件的 SHA-256 前 16 位依次为 `71c775f7b45eda41`、`d8b0863ebaafe437`、`1c2fa21400cc5783`。该比较只适用于指定的公开样本。
