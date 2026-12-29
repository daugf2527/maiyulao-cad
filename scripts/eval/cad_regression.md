# 批量查找 DWG 画图、渲染、算量和回转差异

在根目录运行。需要 Python 3.11 以上、pikepdf 和支持图元追踪的 CLI。只处理可信的、独立的现代 DWG 副本，使用 Model 布局。先筛除天正和需要外部参照的项目。工具只复制主文件，无法保证外参完整。每次运行使用新目录。报告、日志和缩减图都可能含私有数据，只保存在本地。

```bash
set -- tests/fixtures/synthetic_parity_ac1032.dwg tests/fixtures/public_dwgs/lineweights.dwg
python3 scripts/eval/cad_regression.py --bin "$CAD_BIN" --out .oracle_eval/before --dwg-attempts 8 "$@"
python3 scripts/eval/cad_regression.py --bin "$NEXT_BIN" --baseline .oracle_eval/before --out .oracle_eval/after "$@"
```

用第一条命令记录旧版本，用第二条命令测试待验收版本。可传同一个程序检查结果是否稳定。每个子命令超时 300 秒。默认生成 PDF 对照，原生 DWG 缩减用 `--dwg-attempts` 指定每个样本允许的删除尝试数。示例的 8 次只控制耗时。

| 退出码 | 含义 |
|---|---|
| 0 | 所选检查完成，和基线对比没有需复核的变化。已有缺失可持续存在 |
| 1 | 发现新增缺失、覆盖变化、可比几何变化或其他需复核项。加 `--fail-on-loss` 时任何已画未导回的片段也会触发 |
| 2 | 输入、基线或某个检查不完整，优先于 1。其他图和成功环节仍可查 |

## 从报告定位

1. `run.json` 记录版本、二进制哈希、每份文件的内容哈希、实际 DWG 格式、错误阶段、导入统计和复现证据。先看 `errors`。顶层 `complete` 仅表示遍历结束。AC1032 和 AC1021 为核心，AC1024 和 AC1027 为兼容回归。
2. 各哈希目录下的 `edit.jsonl` 记录临时续画一条长度为 5 个图纸单位的线、复开求长和单体渲染。通过 `doctor --replay` 核实同一个新编号。整图转换使用未编辑原图。单体 PNG 仅核实产物和身份，未做像素真值比对。
3. `model.jsonl` 记录整图量长、导出和导入。使用计数器逐项核对 PDF 标记和落盘对象的来源、句柄及编号，按原因核对长度贡献条数。已结束的失败请求仍算异常。脚本对每次追踪调用设置 `MAIYULAO_TRACE_ENTITY_LIMIT=full`，绕开生产默认的每阶段 256 条上限。核对前先读取每个 trace.end 的漏记计数，任一阶段不为 0 时不做抵消，`errors.trace` 记为 `IncompleteTrace`，`suppressed` 列出阶段和条数，退出码为 2。未写明漏记计数的旧版日志同样按不完整处理。完整日志中真实缺少的事件仍报身份或长度贡献不一致。单位冲突时保留原始数据并报错。整图面积、纸空间及打印不在本轮范围内。
4. `findings.json` 逐条列出有绘制指令却没有回转对象的片段。用实例号、类型、片段号和完整放置路径查找。`verified=false` 时函数仅供排查。每张图每种模式只抽一个独立样本，不把全图计数当成剩余片段的根因证据。
5. `unsupported_shadings` 和 `unsupported_patterns` 下的 `original.pdf` 与 `solid.pdf` 保留相同几何和标记。前者只含一个填充，后者仅改为纯色。原样触发指定跳过原因，纯色找回原编号，才关联到当前导入器的 `resolve_paint` 和 `draw_path`。不能独立提取的命令组留待复核。原始页面坐标保留，整页查看可能很小。
6. 可选的 `reduced.dwg` 来自严格编辑事务。保留最外层插入，先尝试删除其他顶层图元，受阻时按类型和分组拆开重试。每次核对剩余句柄、嵌套放置、原编号、整图及两份单图元对照。禁止强制有损写回和拆关联。记录尝试及结果，不能保证全局最小，也不清理未用图块和资源。缩图不能用于脱敏。
7. `parts.json` 存储每个已画片段的绘制次数、输出个数及索引验证结果，另存可比较曲线的原值与回读值。长度用毫米，面积用平方毫米。比较规则见 [单图审计](pdf_entity_audit.md)。`diff.json` 将 `lost_paint`、`new_missing`、`persistent`、`ambiguous_return` 和 `returned` 分开。精确数值变化进入复核，不设全行业统一误差阈值。更换字体、环境及版本时需结合上下文判断。
8. 重跑时先校验旧 PDF 对照文件哈希，再交给候选程序。整图和旧样本都恢复来源且纯色对照正常时，才记录 `identity_restored`。这只能证明对应关系恢复。填充是否看起来一样仍需独立检查。验证脚本由现有 pytest 工作流在两张公开图上运行，私有行业图不会随代码上传。

## 设计依据

- Kumbhakern 和 Gopinath，AutoDiDact，2026 年 11 月预印本，arXiv 2611.20969。参考按结构分组的思想，CAD 中直接使用现有图元类型、放置和引擎的依赖保护。
- Jiang、Tian 和 Chen，DDMT，2026 年 7 月预印本，arXiv 2607.00929。参考变形测试，用只改变填充方式的对照组验证失败。
- John Regehr 的《C-Reduce and Frama-C》和 LLVM 的 llvm-reduce 手册。缩减操作和判断复现的条件分别实现，超时、空图、错误的跳过原因不能替代原问题。
- pikepdf 的 Working with content streams。解析和写入 PDF 指令复用 pikepdf，DWG 编辑、导出、回读及身份核对复用现有 Rust CLI。离线脚本不随产品打包。
