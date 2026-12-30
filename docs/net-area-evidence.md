# 可独立复算的净面图

> **Status:** active · **Owner:** @daugf2527 · **Last verified:** 2026-12-30 · **Applies to:** v13.5.0

从单个布局导出一份新图，保留原图。下例适用于已知以毫米为单位的源图。单位未知时应先确认标定。

```sh
maiyulao-cad measure source.dwg --layout Model --unit mm --rooms --limit 0 --net-drawing net.dwg --json
maiyulao-cad measure net.dwg --replay-areas --json
```

输出支持 DWG 和 DXF。第二条命令只需要净面图。若要限定区域，可以在第一条命令加入 `--bbox`。空结果、分页截断、缺少标定、无法唯一回溯的视口实例或已有同名文件均阻止导出。房间识别触发降级时仍允许导出已识别的候选，回执和复算结果保留 `degraded` 与 `degraded_reasons`。请先检查这两个字段再使用结果。

## 如何核对

- `source_doc_id` 标识输入快照。`snapshot_version` 标识当前输出文件。不同快照里的句柄不能直接比较。
- `areas[].area_evidence` 保留归一化场景中的原始轮廓、子面、墙带、柱岛、差集原点和来源记录。投影视口的 `instances[].model.placement` 表示原生实例在模型中的放置，`viewport.model_to_paper` 表示模型到纸面的变换。边界已经在场景坐标中，复算时不要再次应用放置矩阵。
- `areas[].area_cad` 是在输入场景中重算的未舍入面积。`area_mm2` 乘入 `unit_to_mm` 的平方。新图模型空间的 HATCH 坐标以毫米表示。`net_polygons` 仍使用输入场景坐标。
- `areas[].components[i]` 关联同下标的净面，包含输出图的 `lineage_id` 与当前 `handle_hex`。可用 `query net.dwg --source <lineage_id> --json` 查询该填充。重复的源实体、不同块路径和分离的净面均可保留独立记录。
- 净面图的命名对象字典使用 `MAIYULAO_NET_AREAS_V1`。第三方软件可能移除字典。请在传递或改图后再次运行复算。缺失记录、已失效的实体身份、单位变化或几何变化会报错。复算只验证已记录的填充，其他新增实体不计入合计。

复算从记录的场景边界开始。原始文件未嵌入，不能只凭净面图重新执行源图识别或确认设计意图。记录含源图几何和实例信息，分享时请按源图的保密要求处理。

## 携带证据的 PDF

只有显式指定 `--evidence-pdf` 才会把整套净面记录嵌入单页模型空间 PDF。普通出图不附带这些记录。导出会先验证净面图，再回读临时 PDF，检查通过才发布，已有文件不会被覆盖。

```sh
maiyulao-cad measure net.dwg --replay-areas --evidence-pdf net.pdf --json
maiyulao-cad measure net.pdf --replay-areas --json
maiyulao-cad render net.pdf -o restored.dwg --json
maiyulao-cad measure restored.dwg --replay-areas --json
```

默认回导使用自动比例和来源身份。程序核对页面内容与记录、测量比例、实例、每个环的顶点与面积，成功后从差集输入还原精确模型毫米坐标。回执的 `net_area_components_restored` 给出恢复的面数。手动指定比例或禁用来源身份时，按普通 PDF 路径导入，不恢复证据。输出也支持 DXF。

PDF 复算使用页面里的 `pdf_instance`，回导图另有独立的 `lineage_id` 和句柄。`pdf_history` 按每次导出的先后顺序保存净面图快照、坐标偏移、每点对应的毫米数和按面积项与分量顺序排列的实例列表。每次复算仍从原始场景边界和扣减对象开始。

页面记录的校验值用于检测变化，不能验证签发人。第三方工具可能移除私有记录。需要独立复算时请保留原始证据 PDF，并对收到的文件再次运行 `--replay-areas`。
