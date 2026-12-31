# 图元追踪和只读回放

发布包里的 maiyulao-cad 可以直接录制和回放。默认关闭记录。以下示例在同一工作目录运行，使用新日志和新的输出文件名。

```sh
export MAIYULAO_TRACE_JSONL="$PWD/session.jsonl"
./maiyulao-cad query nested.dxf --origin-index --json > source.json
./maiyulao-cad render nested.dxf --layout Model -o marked.pdf --json
./maiyulao-cad eval --workspace "$PWD" --code 'return cad.importPdf("marked.pdf","restored.dwg",{useSourceIdentity:true})' --json
./maiyulao-cad query nested.dxf --origin-index --returned restored.dwg --json > comparison.json
unset MAIYULAO_TRACE_JSONL
./maiyulao-cad doctor --replay session.jsonl --limit 1000 --json > replay.json
```

Windows PowerShell 可用 `$env:MAIYULAO_TRACE_JSONL = "$PWD\session.jsonl"` 开始记录，使用 `Remove-Item Env:MAIYULAO_TRACE_JSONL` 停止。原始日志也包含常规诊断，可能含本地路径和图纸信息，请保存在受保护的目录。

## 跟一条线

从 source.json 的 instances 选一行，将 instance 的 32 位十六进制值赋给 ID。需要记录下面的操作时保持环境变量开启。

```sh
./maiyulao-cad query nested.dxf --origin-index --source "$ID" --returned restored.dwg --json
./maiyulao-cad measure nested.dxf --source "instance:$ID" --json
./maiyulao-cad render nested.dxf --source "instance:$ID" -o selected.png --json
./maiyulao-cad doctor --replay session.jsonl --source "instance:$ID" --json
```

- lineage_id 跟踪对象的编辑历史。复制或打断可能产生新编号。用事件的 trace_id 查同次请求中的输入和输出。handle 只在对应文档内有意义，可能被复用。
- instance 区分一次出图中的实际放置。placements 从外到内列出块、句柄、阵列行列和所在文档。外部参照的叶节点可能没有持久编号。请同时保留出图时的源图、外参、布局和索引。PDF 只存短标记，单独拿到 PDF 无法还原整条路径。
- returned.outputs 列出回转对象。回转后使用新编号，pdf_origin 保留出图实例、类型和片段。一个实例可以拆出多条记录。matched 只表示来源标记在索引内匹配。核对真实 PDF 标记与几何请另用 [离线审计](../scripts/eval/pdf_entity_audit.md)。按原比例导入时，把出图返回的 model_mm_per_paper_mm 作为毫米图纸的 scale 传给 importPdf。
- 命令行索引适用于默认未裁剪的 Model 布局。instance 选取单个图元目前支持 Model 的查询、渲染和算量。重叠实例按路径与阵列位置区分。没有唯一对应时返回错误。嵌套块定义不提供按此编号直接修改的接口。

## 读日志

`doctor --replay session.jsonl --trace-id REQUEST_ID --offset 0 --limit 1000 --json` 按请求查看。按 source 过滤时只返回匹配的图元事件。不带前缀的 ID 匹配全部身份字段，包括 lineage_id、handle、source_ref、parent 和 placements。`instance:ID` 只匹配这一次放置：索引行、PDF 标记、回转记录、instance 或 pdf_origin.instance 等于该值的事件，以及以 `instance:ID` 发起的选取请求。失败的选取请求也会返回，其 detail.selector 为 instance。共用谱系、句柄或上级块的其他放置不会混入。13.4.0 及更早的日志没有 selector 字段，按 instance 过滤查不到当时失败的实例请求，可改用不带前缀的 ID。失败请求也可能有结束记录，检查每条的 outcome 和编辑事件的 published。complete 表示选中的请求都已结束。truncated 为真时，下一页 offset 增加本页 events 的实际条数。截断的 JSON 行、跳号和不支持的版本会报错。普通诊断计入 diagnostics_skipped，仍可在原始日志按 trace_id 与 seq 对照。

trace.end 的 ok 表示这次请求是否失败，error_code 是结束时记下的稳定错误码。Web 请求按 OpenTelemetry HTTP 服务端约定：5xx 是服务端失败，ok 为 false；4xx 是调用方的问题，ok 仍为 true，error_code 只作回复备注，取响应体里的稳定码（如 NOT_FOUND），没有时记 HTTP_ERROR。判断请求是否失败请看 ok，不要看 error_code 是否为空。

默认每个请求的每个阶段最多写入 256 条 trace.entity，避免大图日志失控。trace.begin 的 entity_limit 写明当次上限，trace.end 的 trace_entity_suppressed 与 trace_entity_suppressed_by_stage 写明各阶段计数但未写入的条数，没有漏记时为 0 和空对象。回放把所选请求的漏记汇总到 entity_events_suppressed 与 entity_events_suppressed_by_stage。complete 只说明请求已结束，漏记不为 0 时日志不能用于逐条对账。需要完整记录时另设 `MAIYULAO_TRACE_ENTITY_LIMIT=full`，或给出更大的正整数上限；0、负数和无法解析的值沿用默认 256。完整记录会使日志随图元数线性增长，仍受单文件 1 GiB 上限约束。

回放按记录顺序展示操作和来源关系，不执行原脚本，也不会重建历史几何。整图 Model 长度统计用 measure.contribution 记录所选范围内每行的原始贡献和原因。用单体查询得到的 source_ref 过滤，length_before_xclip 是裁剪和单位换算前的长度。面积和布局算量未逐条记录。编辑的输入和输出用 revision_id 和 transition 配对。日志单文件上限 1 GiB，回放最多读取十万次请求、单行 64 KiB，每页最多 1000 条和 8 MiB 输入记录。长任务请在请求之间轮换日志，保留原图和成果文件。

## 批量定位与回归

使用[离线回归工具](../scripts/eval/cad_regression.md)核对追踪日志、抽取单填充对照图、缩减原生 DWG 副本，并对比修复前后的图元身份和可比几何。
