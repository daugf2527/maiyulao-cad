# 可独立复算的净面图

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
