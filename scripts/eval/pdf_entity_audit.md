# 逐图元核对分层 PDF 和回转图

适用于本程序生成的单页 Model 分层 PDF。工具离线运行，输入应来自可信图纸。需要支持 `rawEntities({lineage:true})` 的 maiyulao-cad 命令和装有 pikepdf 的 Python 3。运行时没有新增 Python 依赖。

在仓库根目录执行下列命令，输出目录需为空或尚未创建。可以用 `--bin` 指定本机 CLI 文件。

```sh
python3 scripts/eval/pdf_entity_audit.py tests/fixtures/public_dwgs/canteen.dwg --out audit-canteen
```

工具会渲染 `model.pdf`，按出图比例和 `useSourceIdentity:true` 导入 `copy.dwg`，重新打开两张图核对，在目录内生成 `audit.json`。比例未知时采用纸面模式，不推算实际长度或面积。

如果已有三份对应文件，可以跳过出图和回转。请自行确认回转时用的是本页实际比例和保留来源模式，标记无法证明文件真伪。

```sh
python3 scripts/eval/pdf_entity_audit.py original.dwg --pdf model.pdf --copy copy.dwg --out audit-existing
```

退出码 0 表示成功生成报告，仍需检查差异。解析失败、查询截断且无法继续、原图快照改变或命令失败时返回非零。每个子进程的最长等待时间为 300 秒。

## 找到问题图元

下面的例子按原图句柄列出缺少 PDF 标记的候选对象，再按长度绝对差找出偏差最大的十个对象。

```sh
jq '.entities[] | select(.flags | index("missing_pdf_mark")) | {handle,source_type,layer,id}' audit-canteen/audit.json
jq '[.entities[] | select(.geometry.length.delta != null)] | sort_by(.geometry.length.delta | abs) | reverse | .[:10] | map({handle,id,length:.geometry.length})' audit-canteen/audit.json
```

每条记录以原始 `lineage.id`、PDF 的实例号和回转图的 `pdf_origin.instance` 进行关联。仅顶层对象能直接绑定。不同片段按 `part` 分开，不用坐标、图层名或相似度推测身份。

| 报告字段 | 怎么理解 |
|---|---|
| `missing_pdf_mark` | 原图顶层对象没有对应标记。需检查隐藏状态、非打印层、裁剪和类型支持，不能直接断定漏画 |
| `hidden_without_mark`、`placement_container` | 隐藏或冻结图层上的对象、块参照容器均单列 |
| `unresolved_instance` | 无法对应顶层对象的实例，可能是嵌套块、阵列、外参或来自其他图的编号 |
| `empty_span` | 标记范围内没有绘制命令 |
| `paint_not_imported` | 存在绘制命令，回转查询没有该片段。需检查裁剪、图片或未支持的绘制方式 |
| `repeated_mark` | 同一实例内同一片段号出现多次。不同片段不会触发 |
| `multiple_outputs_for_part` | 一个片段对应多个回转对象，可能来自分解或重复，不自动扣除 |
| `import_without_mark`、`import_without_paint` | 回转对象有来源，但对应 PDF 缺标记或标记内没有绘制命令 |
| `unassigned_outputs` | 回转查询缺少来源或不在顶层的具体对象，含句柄和原因 |
| `unmarked_paint_ops` | 未标记的页面绘制指令，可能包含背景。Do 指令按一次调用记录，不判断内部是否有图形 |
| `geometry` | 原生 query 曲线几何，长度为 mm，闭合面积为 mm²。`delta` 等于回转值减原值。原始 `source_geometry` 和各 `outputs` 使用各自文件单位，见 `source_units` 与 `returned_units` |
| `unavailable` | 单位未知、来源不唯一、覆盖待查、开放曲线无闭合面积、非曲线或混合图形。不会把未知填成零 |

`summary` 的问题标志按实例计数，允许重叠。`empty_spans_total` 和 `repeated_spans_total` 按标记段数计，后者只计算同一片段首次出现后的次数。`unimported_painted_parts` 按绘制片段计。单个对象缺少部分片段，也会保留有问题的片段号。报告不将绘制指令视为像素可见的证明，不递归解释第三方文件的 Form 资源。

几何比较只适用于来源明确的直接曲线。多个独立开放片段可合计长度。多条边界、填充孔洞或散线不能据此推算净面积，正式算量仍需查看原图的 measure、loops 和 audit。另请查看 `queries`、`plot_warnings` 和 `import` 中的降级、缺失资源和未支持内容。

## 离线回归测试

```sh
python3 scripts/eval/test_pdf_entity_audit.py
```
