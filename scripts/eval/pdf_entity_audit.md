# 逐图元核对分层 PDF 和回转图

适用于本程序生成的单页 Model 分层 PDF。工具离线运行，输入应来自可信图纸。需要支持 `rawEntities({lineage:true})` 的 maiyulao-cad 命令和装有 pikepdf 的 Python 3。运行时没有新增 Python 依赖。

在仓库根目录执行下列命令，输出目录需为空或尚未创建。可以用 `--bin` 指定本机 CLI 文件。

```sh
python3 scripts/eval/pdf_entity_audit.py tests/fixtures/public_dwgs/canteen.dwg --require-index --out audit-canteen
```

工具会渲染 `model.pdf`，按出图比例和 `useSourceIdentity:true` 导入 `copy.dwg`，重新打开两张图核对，在目录内生成 `audit.json`。比例未知时采用纸面模式，不推算实际长度或面积。

`--require-index` 要求 CLI 支持 `query --origin-index`。去掉该参数后，旧版命令缺少这个选项时只核对顶层图元，终端会显示警告，报告中的 `origin_index.mode` 为 `top_level_only`。新版命令能生成索引时为 `origin_index`。索引执行失败、结果截断或快照不符都会停止，不会切换成旧版结果。

已安装的命令行程序也能独立对照两张图，下面的命令不需要 Python。它检查原图的渲染索引和回转文件保存的来源。还要查 PDF 中间是否真的画了这个片段时，再用上面的离线核对脚本。

```sh
maiyulao-cad query tests/fixtures/public_dwgs/canteen.dwg --origin-index --returned audit-canteen/copy.dwg --json
```

如果已有三份对应文件，可以跳过出图和回转。请自行确认回转时用的是本页实际比例和保留来源模式，标记无法证明文件真伪。

```sh
python3 scripts/eval/pdf_entity_audit.py original.dwg --pdf model.pdf --copy copy.dwg --out audit-existing
```

退出码 0 表示成功生成报告，仍需检查差异。解析失败、查询截断且无法继续、原图或回转图快照改变、命令失败时返回非零。每个子进程的最长等待时间为 300 秒。

## 从块内图元追到回转对象

以下命令从报告中挑出第一个有绘制记录和回转对象的嵌套实例。第一条查放置路径和原图几何，第二条逐个查询回转后的新编号。

```sh
report=audit-canteen/audit.json
uid=$(jq -er 'first(.entities[] | select(.binding == "nested" and any(.parts[]; .indexed_paint_match)) | .id)' "$report") &&
maiyulao-cad query tests/fixtures/public_dwgs/canteen.dwg --layout Model --source "instance:$uid" --json
jq -r --arg id "$uid" '.entities[] | select(.id == $id) | .parts[].outputs[].lineage_id // empty' "$report" |
while read -r returned; do
  maiyulao-cad query audit-canteen/copy.dwg --layout Model --source "$returned" --json
done
```

每个 `id` 是 PDF 实例号。顶层图元使用原图的 `lineage.id`。嵌套实例的 `source_path.placements` 从外到内记录每次块放置的编号、句柄、图块名和阵列行列。叶图元本身的编号在 `source_path.lineage_id`，未初始化的外参对象可能为空。同一个定义在多个位置使用时，叶图元编号可能相同，实例号互相独立。`source_document_id` 只用于本次快照内匹配。

脚本先核实最外层块参照的编号和句柄，再用文档、完整插入路径、块路径和叶图元句柄对应查询结果。几何有多个候选时不计算差值。每个 `parts[].outputs[]` 单独列出回转图中的句柄、编号和图元类型。原图的编号不能直接用于编辑回转图。若输入图本身已经经过转换，可查看 `source_path.pdf_origin` 追到它保存的上次来源。

## 找到问题图元

下面的例子按原图句柄列出缺少 PDF 标记的候选对象，再按长度绝对差找出偏差最大的十个对象。

```sh
jq '.entities[] | select(.flags | index("missing_pdf_mark")) | {handle,source_type,layer,id}' audit-canteen/audit.json
jq '[.entities[] | select(.geometry.length.delta != null)] | sort_by(.geometry.length.delta | abs) | reverse | .[:10] | map({handle,id,length:.geometry.length})' audit-canteen/audit.json
```

不同片段按 `part` 分开，不用坐标、图层名或相似度推测身份。

| 报告字段 | 怎么理解 |
|---|---|
| `missing_pdf_mark` | 原图顶层对象没有对应标记。需检查隐藏状态、非打印层、裁剪和类型支持，不能直接断定漏画 |
| `hidden_without_mark`、`placement_container` | 隐藏或冻结图层上的对象、块参照容器均单列 |
| `binding` | 来源按 `top_level` 顶层、`nested` 块内放置、`unresolved` 未定位、`ambiguous` 有歧义分开。来源可定位仍可能有片段异常 |
| `unresolved_instance`、`ambiguous_instance` | 未找到可靠来源，或同一实例号对应多个渲染记录、顶层信息冲突。保留 `candidates` 供核查 |
| `indexed_without_mark`、`not_in_origin_index` | 索引有嵌套实例但没有 PDF 标记，或 PDF 或回转中记录的实例没出现在原图渲染索引 |
| `part_out_of_range`、`origin_kind_mismatch` | 片段号超出原图渲染范围，或 PDF 标记、回转来源类型与索引不一致 |
| `partial_pdf_marks` | 实例有标记，但未覆盖索引中的所有图元片段。未绘制或裁剪也可能造成间隔，暂不比较整条几何 |
| `indexed_paint_match` | 有唯一索引记录，片段号有效，PDF 有且仅有一个对应标记区间且有绘制命令，至少有一个回转对象，所有来源类型一致。分拆为多个回转对象仍可能符合 |
| `empty_span` | 标记范围内没有绘制命令 |
| `paint_not_imported` | 存在绘制命令，回转查询没有该片段。需检查裁剪、图片或未支持的绘制方式 |
| `repeated_mark` | 同一实例内同一片段号出现多次。不同片段不会触发 |
| `multiple_outputs_for_part` | 一个片段对应多个回转对象，可能来自分解或重复，不自动扣除 |
| `import_without_mark`、`import_without_paint` | 回转对象有来源，但对应 PDF 缺标记或标记内没有绘制命令 |
| `unassigned_outputs` | 回转查询缺少来源或不在顶层的具体对象，含句柄和原因 |
| `unmarked_paint_ops` | 未标记的页面绘制指令，可能包含背景。Do 指令按一次调用记录，不判断内部是否有图形 |
| `geometry` | 原生 query 曲线几何，长度为 mm，闭合面积为 mm²。`delta` 等于回转值减原值。原始 `source_geometry` 和各 `outputs` 使用各自文件单位，见 `source_units` 与 `returned_units` |
| `unavailable` | 单位未知、来源不唯一、覆盖待查、开放曲线无闭合面积、非曲线或混合图形。不会把未知填成零 |

`summary` 中四种 `binding` 各有 `*_pdf_instances` 和 `*_outputs` 两种计数。前者之和为 PDF 中的实例数，后者之和再加 `unassigned_outputs` 为全部回转对象数。`indexed_paint_outputs` 仅统计通过上述片段核验的回转对象，旧程序缺少索引时为零。`returned_with_lineage` 统计回转图中能查到本图编号的对象。来源匹配和本图编号是两项独立检查。

问题标志按实例计数，允许重叠。`empty_spans_total` 和 `repeated_spans_total` 按标记段数计，后者只计算同一片段首次出现后的次数。`unimported_painted_parts` 按绘制片段计。单个对象缺少部分片段，也会保留有问题的片段号。报告不将绘制指令视为像素可见的证明，不递归解释第三方文件的 Form 资源。

几何比较只适用于来源明确的直接曲线。多个独立开放片段可合计长度。多条边界、填充孔洞或散线不能据此推算净面积，正式算量仍需查看原图的 measure、loops 和 audit。另请查看 `queries`、`plot_warnings` 和 `import` 中的降级、缺失资源和未支持内容。

## 离线回归测试

```sh
python3 scripts/eval/test_pdf_entity_audit.py
```
