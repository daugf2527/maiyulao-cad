# PDF 导出验证

## A01 原子发布

普通导出、多图框导出和差异红线共用 `pdf_export/publication.rs`。先完成 krilla 文档并检查页数，再在输出目录独占建临时文件，写入、同步、关闭并复查取消状态，最后使用 `TempPath::persist` 替换目标。拒绝覆盖输入图纸。多布局中任一选中页面失败都会中止发布。

2026-12-12 在 Linux 执行 `cargo +1.98.0 test --no-default-features --features cli --lib pdf_export::publication`，两项测试通过。覆盖取消、源文件保护、替换失败、临时文件清理和两个请求同时写入同一目标。Windows 独占打开目标的用例已编写，待 Windows 验证。

平面和分层两条路径均已通过 `scripts/eval/refactor_gate.py <CLI> --case P01`。pikepdf 关闭恢复后，`style.dxf` 与 `legendobj.dxf` 各输出一页，无语法警告，标题均与文件名一致。

## B14 可切换图层

2026-12-12 联合验收后默认开启分层。默认模式转换失败时发布经过校验的 krilla 原件，并报告 `pdf_layers_unavailable`。设置 `CADPEEK_PDF_OCG=0` 可切回平面输出。显式筛选图层或设置 `CADPEEK_PDF_OCG=1` 时要求分层，转换失败会报错并保留旧目标。图层范围为 RichSceneIR 实际交给 PDF 后端的图元，前端已过滤的隐藏图元无法通过 PDF 重新显示。

krilla 0.8.2 的 `Surface::start_tagged` 和 `end_tagged` 标记每页连续的图层区段，保留绘制顺序。lopdf 只处理本次生成的文档，将标记转换成 `/OC … BDC` 与 `EMC`，在独立页资源和文档目录中关联可选内容组。复用的 Form XObject 由外层的绘制调用决定可见性。

2026-12-12 在 Linux 使用 debug CLI 跑过 `tests/test_pdf_layers.py` 的 4 项集成测试。MuPDF 通过图层面板关掉 LEFT，Poppler 读取将 LEFT 默认关闭的同一页内容，两者的变化均限于左侧图元，右侧锁定图层保持不变。另两项实测核对 SVG、PNG、默认分层 PDF、单条标签的样式与边界，以及 MCP 图层筛选后的标签和返回图像 MIME 类型。默认模式重新通过 P01。

## C11 画布投影

位图、SVG、像素标签共用 `render::Viewport`，由输出宽高反推出标签画布时也复用同一组留白、比例、偏移和 UCS 变换。SVG 坐标保持双精度，位图在送入 tiny-skia 前转换成单精度。

2026-12-12 用 `cargo +1.98.0 test --no-default-features --features cli --lib -- svg_labels pixel_projection` 跑过 5 项测试。新用例覆盖负坐标、反序边界、四个角点、4 种 UCS 角度及 5 种画布尺寸。单独合并投影后，`style.dxf` 在 880 像素的 SVG 与合并前逐字节一致。后续文字样式修正会改变该文件的文字元素。

## B13 字体缓存

2026-12-12 已把 PDF 的第二份全局字体表移到 `LazyFont` 的 `OnceLock`。PDF 和字形度量共用同一版本的字体字节和实际 TTC 索引。请求重新选择可读取的候选文件，文件路径、候选索引和 `FileVersion` 共同决定复用。文件校验、读取、解析及淘汰对象释放都在表锁外进行。缓存仍限制为 4 个字体对象，显式清理 PDF 字体也会清掉关联的字形度量缓存。

Linux 运行 `cargo +1.98.0 test --no-default-features --features cli --lib -- font_cache pdf_export svg_labels pixel_projection`，13 项通过。新增测试先让用户指定的字体缺失，安装后再次读取，再用等长文件替换并恢复修改时间。两次读取的 PDF 字体均可建立，替换后不再复用旧字体对象。本项覆盖 TTF、TTC、OTF 加载入口，SHX 目录缓存另计。

### B13 解码

`DocDecodeCtx::decode_mtext_spans` 保留 acadrust 返回的段落和样式段，在对应字体上下文中处理符号和上下标。检查入口继续从同一结果生成规范化纯文字。2026-12-12 运行 `cargo +1.98.0 test --no-default-features --features cli --lib -- mtext decode_ctx`，3 项通过。

### B13 样式段和标签画布

统一的 MTEXT 排版适配器位于 `rich_ir/text_layout.rs`，使用 acadrust 的 `SpanProperties`、`MTextLineSpacing` 以及字体实际 advance。保留段落间距、附着点、文字方向、行内下划线、颜色、高度和宽度因子，交给各后端的每一段都有独立基线原点。已删除只读首色的扫描函数和两遍手写平均字符宽度换行。超长行分段输出，避免单段 512 字符的后端限制。

CLI 和 MCP 同时请求图片与标签时复用同一份 RichSceneIR、字体、SHX、图层过滤和实际画布。自动留白无需从报告的四舍五入坐标猜测，JPEG 二次缩图按实际宽高分别缩放标签。实测发现旧版 PNG 扩展名输出 JPEG，现由 tiny-skia 输出真正的 PNG，JPEG 继续按目标大小编码。2026-12-12 Linux 通过 21 项文字、SHX、投影、SVG 与 PDF 单测。1200 × 480 的 `style.dxf` 实测位图为 PNG，两段文字合成一条标签，SVG 输出红绿两段，字号为 51.69 和 103.38。

### B13/B14 真实图纸抽验

跨行业与国内开发清单各按非空文件大小选取 6 个位置，分位分别为 2/12、4/12、6/12、8/12、9/12、10/12。两套清单共 12 张均能解析 SVG、PNG 和标签，PNG 和 SVG 报告的 CAD 边界相同。每张各导出平面、分层 PDF，MuPDF 对拍页数、标题、提取文字和默认像素，12/12 一致。此处未动用留出集，也没有逐字与 CAD 原生阅读器比对。

两张国内图在 720 像素时位图未显示文字，复测证实字号均低于既有的 1.5 像素过滤线。第一张的最大字号由 1.061 增至 6.410 像素后，4096 像素位图显示 288 段。第二张放大到 4096 像素后最大字号仍仅 0.526 像素。现在 PDF 保留小字号，以上两张分别提交 308、352 段绘制。SVG 保留实际字号，位图沿用小字号过滤，阅读极小字需局部放大。数字是各后端提交的段数，不能等同于可辨识的字数。复杂文字整形、BigFont 原生字形逐字对照和 Windows 验收仍需补充。

### 空图行为复核

跨行业库最小的非空 DXF 仅有 35 字节，包含空的 ENTITIES 段。2026-12-12 对照基线、A00、B12c、B13 和集成构建，5 份二进制的 query 总数均为 0，SVG 返回 0 个图元。未指定范围时 PDF 均以 `EMPTY_DRAWING` 返回退出码 1，并已验证现有目标未被覆盖。该样本应按无可绘制边界单列。

### B13 排版上限及并发复查

2026-12-12 增加行内样式作用域、居中附着、竖排、长行拆分和异常上限测试，相关 Rust 测试累计 24/24 通过。无自动换行的 1,025 个中文字符拆成三段，拼回后逐字一致。单个 MTEXT 最多支持 8,192 个排版段。实测竖排 8,200 字符触发保护，PDF、PNG 和 SVG 都报 `ResourceLimit` 并保留已有目标文件。字体加载复用文档缓存的按键锁和可取消等待，清缓存后旧代次的字体不会回填。现有 TTF 字形度量、缩放和颜色均已对拍，未实现全量系统字体族自动匹配及复杂脚本的统一字形整形。

## 第六阶段 · 分层四通道输出一致性与缺 SHX 口径实测（2026-12-12）

- **31 张分层图纸四通道对拍**（15 公开 DWG + 8 跨行业 + 8 国内开发集，同一冻结候选构建）：
  - 除 1 张零几何实体空图（`ACadSharp_geoloc.dwg`）按预期返回 PDF `EMPTY_DRAWING` 与 `tile_count=0` 外，其余 **30/30 非空图纸**的 PNG、SVG、PDF 与 `--tiles` 全部成功生成；
  - `inspect.bbox == png.bbox == svg.bbox == pdf.bbox` **30/30 守恒一致**；
  - 全部 **30/30** PDF 经 `pikepdf.open(..., attempt_recovery=False)` 严格无恢复打开，**0 语法警告**；
  - 28 张顶层/分层批次峰值 RSS：`inspect` 181.1 MiB、`png` 223.3 MiB、`svg` 167.4 MiB、`pdf` 716.9 MiB、`tiles` 221.3 MiB。
- **缺 SHX 字体口径分解**：全库 1,872 份唯一图纸 `inspect` 实测共 683 张报告 `missing_shx_fonts`（其中跨行业 222 张文字数为 0，仅样式表声明引用；461 张含文字实体）。在分层 31 图中，顶层 28 图里 7/7 含文字且报缺 SHX 的图纸均已通过系统 TTF / 内置矢量替代绘制出真实文字（2 张小缩略图因 800 px 下字号低于 1.5 px 过滤线而在位图跳过，PDF 仍保留完整矢量文字）。外部 AutoCAD 视觉逐字对照与 Windows 字体栈待第六阶段跨平台 CI / 外部环境验收。
