# cadpeek v4.0「顶级刺客」演进蓝图（Master Blueprint）

> 定位：面向 AI Agent 与工程后端的手术刀级无头 CAD 解析、空间索引、高保真视觉切片与审图真值引擎。  
> 核心原则：**复用经过验证的 C/C++/Rust/Python 成熟底座，只写高密度胶水调度与结构化协议层，零冗余、零造轮子。**

---

## 一、核心论点（Core Thesis）

### 1. 保留 `ODAFileConverter` 作为 DWG→DXF 转换底座

在 821 张真实水电与复杂工程 DWG 压测中，`ODAFileConverter` 取得了 **821 / 821 = 100.0%** 的稳定通过率。v4.0 **明确保留 ODA 作为唯一默认 DWG→DXF 转换器**，不替换为纯开源解码器（如 Rust `acadrust` 或 Go `go-cad` / C `LibreDWG`），具体工程依据如下：

| 维度 | `ODAFileConverter`（现役基线） | Rust `acadrust` | Go `go-cad` / `LibreDWG` |
|---|---|---|---|
| **实测通过率** | **821 / 821 (100.0%)** | 未达生产无损标准 | 存在现代版本解析失败风险 |
| **格式覆盖 (AC1009–AC1032)** | 完整覆盖 R12–R2024 | 支持 R12–R2018+ 读取，但严苛模式下遇未知扩展记录易报错 | AC1027 (2013+) / AC1032 (2018+) 压缩对象流偶发解压缩或映射失败 |
| **自定义代理实体与扩展数据** | 原生保留代理图形、XData、扩展表记录与字体代码页 | 第三方插件对象需退化到 `failsafe` 跳过非图形字典；动态块参数约束与复杂合并表元/ColorBook 易损 | 自定义实体与复杂 ACIS/动态块丢失率高，写回能力受限 |
| **工程维护风险** | 仅作为单次可缓存外部进程调用，稳定可控 | 升级/补丁依赖上游社区修复边缘畸形文件 | 同上，且难以在生产环境兜底天正/行业畸形 DWG |

### 2. 真正的性能瓶颈与刺客级解法

v3.0 的性能与内存瓶颈**不在 ODA 单次转换**，而在于后续操作反复触发全量 Python 内存解析：
- 每次调用 `inspect` / `search` / `crop` / `frames` 都要重新执行 `ezdxf.readfile()` 并将整张 DXF（动辄 40 MB / 46.5 万实体）完整重建为 Python 对象树；
- `\M+5` GBK 编码预处理若整文件读入内存做字符串替换，会产生双倍内存峰值与并发缓存竞态。

v4.0 的破局之道：
1. **流式 `\M+5` 编码预处理 + 进程级文件锁原子缓存**：把“打开 DXF”变成低内存流式管线，并写入持久化磁盘缓存；
2. **持久化 SQLite R*Tree 索引（`.v4.sqlite`）**：首次建索引后，`search`、`crop`、`frames`、局部几何查询直接走 C 级 `SQLite R*Tree` + `FTS`/索引查询，彻底跳过重复全图解析；
3. **进程隔离的 `FastAPI` + `MCPServer` 长驻服务**：大 DXF 解析在受控 Worker 中隔离运行并配合 `DisplayList` / R*Tree 按需输出，防止内存碎片滞留。

---

## 二、复用成熟库技术栈（Zero-Reinvention Stack）

| 层级 | 选用组件与已验证版本 | 核心复用能力 |
|---|---|---|
| **DWG/DXF 核心与拓扑** | `ezdxf >= 1.4.5` | `ezdxf.dwginfo`（零全图加载探测版本/代码页）、`ezdxf.xref`（XREF 外部参照绑定/嵌入）、`ezdxf.edgesmith` & `ezdxf.edgeminer`（线段归并与闭合环挖掘）、`ezdxf.revcloud`（修订云线生成）、`ezdxf.xclip`（裁剪边界解析）、`Frontend.draw_entities`（局部实体精确重绘）、`Configuration.hatching_timeout`（密实填充熔断） |
| **字体与编码诚实边界** | `ezdxf.fonts.shapefile` + TTF 回退 | **`ezdxf.fonts.shapefile` 仅支持单字节西文/符号 `.shx`（遇到双字节 BigFont `.shx` 如 `hztxt.shx`/`gbcbig.shx` 会抛出 `UnsupportedShapeFile`）**。因此 v4.0 采用务实混合方案：**单字节 SHX 走原生矢量字形渲染，双字节 BigFont 保持 `\M+5` GBK 解码 + TTF 中文字体精准回退** |
| **矢量光栅化与向量表格** | `PyMuPDF >= 2.0` (`pymupdf`) | `DisplayList`（整页矢量只编译一次，毫秒级多视口裁切渲染）、`Page.find_tables()`（向量格网表格提取） |
| **C-GEOS 空间几何引擎** | `shapely >= 2.0` (实测 `2.2.0`) | `STRtree`（O(N) 空间索引与邻域/相交查询）、`polygonize`（散碎线段自动闭合构面） |
| **持久化空间索引库** | Python 标准库 `sqlite3` (实测 `3.53.1`, `ENABLE_RTREE`) | 原生 R*Tree 虚表存储百万级实体 bbox，零外部数据库依赖 |
| **图论与语义绑定** | `networkx >= 3.0` (实测 `3.7`) | 引线（`LEADER`/`MULTILEADER`）↔ 构件轮廓 ↔ 文本标签图谱关联与连通分量分析 |
| **Agent 与 HTTP 服务化** | `mcp >= 2.0` (实测 `2.3.0`) + `FastAPI` (`0.165.2`) + `uvicorn` (`0.56.0`) | `mcp.server.mcpserver.MCPServer`（`mcp 2.x` 中已将 `FastMCP` 重命名为 `MCPServer`）+ FastAPI 进程隔离后端 |

---

## 三、四阶段演进路线（Phases 1–4）

### Phase 1：流式底座、持久化 SQLite R*Tree 与进程隔离服务
1. **流式 DXF `\M+5` 转换**  
   以固定块大小/逐行流式扫描替换 `\M+5` 转义编码并写临时文件，消除超大 DXF 全量读入引发的双倍内存峰值。
2. **并发安全与缓存治理**  
   - 引入 `fcntl.flock` 文件锁保护 ODA 转换与缓存写入，消除多并发下竞态损坏；
   - 统一采用“写临时文件 + `os.replace` 原子替换”；
   - 新增 LRU 磁盘缓存治理与环境变量 **`CADPEEK_CACHE_MAX_GB`**，自动按最近访问时间清理过期 DXF/索引/缩略图。
3. **持久化 SQLite R*Tree 空间/文本/表格缓存（`.v4.sqlite`）**  
   - R*Tree 虚表（`entities_rtree`）：持久化存储实体 `handle`、图层、类型、精确 `xmin/ymin/xmax/ymax`；
   - 元数据/文本/表格表：存储解码后文本、块属性、`ACAD_TABLE` 内容、图层与视图元数据；
   - 索引命中后，`search` / `crop` / 局部统计**无需二次调用 `ezdxf.readfile()`**。
4. **头探测、XREF 与天正桥接**  
   - 基于 `ezdxf.dwginfo` 在毫秒级获取 DWG 版本、代码页与基础摘要；
   - 可选 XREF 自动发现与嵌入（基于 `ezdxf.xref`），避免底图缺失；
   - 预留 `t3-conv` 外部桥接配置钩子，兼容已配置的异构/天正图纸预处理流水线。
5. **进程隔离 `FastAPI` + `MCPServer` 服务（`cadpeek mcp` / `cadpeek serve`）**  
   - CLI 新增 `cadpeek mcp`（stdio / Streamable HTTP MCP 工具暴露）与 `cadpeek serve`（FastAPI REST 服务）；
   - 大文件解析放入受控子进程 Worker 隔离执行，防止单张超大图纸内存峰值拖垮常驻网关；
   - `crop` 工具与接口原生支持双坐标系：**世界坐标 (`mode="world"`)** 与 **归一化坐标 `[0..1000]` (`mode="norm"`)**，直接契合多模态大模型（VLM）视觉定位框。

### Phase 2：局部全保真渲染与高精度几何引擎
1. **空间过滤全保真 `crop`**  
   利用 `.v4.sqlite` R*Tree 仅加载视口相交实体，保留 `HatchPolicy.NORMAL` 与 `LinePolicy.ACCURATE`，通过 `Frontend.draw_entities` 定向绘制，实现局部放大图线型/填充 100% 原汁原味还原。
2. **宏观视图超时熔断**  
   全图宏观预览启用 `Configuration.hatching_timeout`，遇到异常密实 `HATCH` 自动优雅降级，保证总图预览永不超时卡死。
3. **`PyMuPDF DisplayList` 复用**  
   多图框切分（`frames`）与连续多区 `crop` 复用同一 `pymupdf.DisplayList`，避免重复编译 PDF 矢量指令。
4. **WCAG 自适应高对比度色彩引擎**  
   覆盖完整 **255 ACI 索引色 + 24-bit TrueColor**，按 WCAG 相对亮度（Relative Luminance）动态计算前景/背景对比度，在深色与浅色主题下均自动消除“黑底深蓝线/白底浅黄线”不可见问题。
5. **字体度量与打印样式增强**  
   - 单字节 SHX 矢量解析（`ezdxf.fonts.shapefile`）+ 双字节 BigFont TTF 回退；
   - 精确应用文字 `width_factor` 宽高比（修复长文本横向溢出误判）；
   - 支持 `.ctb` 打印样式表颜色与线宽映射。
6. **O(N) 无限容量几何与非截断包围盒**  
   - 使用 `shapely.STRtree` 替换 O(N²) 邻域遍历，支持**无限数量同心圆/孔位聚类**；
   - 消除 `INSERT` 嵌套层级截断，结合 `ezdxf.xclip` 裁剪边界与 `SPLINE` / `ELLIPSE` / `SOLID` / `HATCH` 真实曲线采样，输出精确世界包围盒；
   - 完整重构 `detect_frames`：统一识别 **`INSERT` 图框块**、**4-`LINE` 闭合矩形框**以及结合 `$UCSXDIR` 的**任意角度旋转图框**。

### Phase 3：轻量审图拓扑与数值真值校验（Lightweight Audit Topology）
1. **混合工程表格提取**  
   在原生 `ACAD_TABLE` 之外，结合 `shapely.polygonize` 与 `pymupdf.Page.find_tables()`，实现由零散 `LINE + TEXT` 绘制的传统工程表格（材料表、工程量表、参数表）全自动单元格结构化还原。
2. **`DIMENSION` 篡改检测器（真假尺寸核验）**  
   逐一比对标注文本显示值（`shown`）与 CAD 实体真实几何测量值（`measured_cad`），在可配容差下自动标出“手动改字掩盖尺寸误差”的高风险标注。
3. **`networkx` 语义拓扑绑定与闭合面积核验**  
   - 构建 `LEADER` / `MULTILEADER` ↔ 构件边界 ↔ 文本说明的 `networkx` 关系图，准确回答“这条引线指向哪个构件/孔号”；
   - 结合 `ezdxf.edgesmith` / `edgeminer` 与 `shapely.polygonize` 进行容差闭合环面积提取，与图中标注面积文字交叉核验。

### Phase 4：版本差分、通用算量与百图黄金基准
1. **`cadpeek diff` 三级差分与自动云线**  
   - **Tier 1**：Handle + EntityType 精确比对（增/删/属性变更）；
   - **Tier 2**：量化几何指纹 + `shapely.STRtree` 空间容差对齐（捕获重存/局部微移导致的无 Handle 匹配实体）；
   - **Tier 3**：表格单元格与图块计数语义级差异汇总，并调用 `ezdxf.revcloud` 生成带红线修订云线的差异 DXF 与可视化叠加图。
2. **`cadpeek stats` 通用算量聚合**  
   按图层、块名、线长、闭合面积与构件数量输出标准化工程量清单 JSON，零领域硬编码。
3. **跨行业 100 张黄金回归基准（Golden Benchmark）**  
   覆盖建筑、结构、水电、市政、机械、电气等 100 张代表性图纸，固化 CI 基准监控：**转换通过率、冷/热态耗时、RSS 内存峰值、表格与尺寸召回准确率**。

---

## 四、明确不做什么（Non-Goals 边界）

为确保 v4.0 保持“顶级刺客”般的精悍与高可靠性，以下方向**明确排除在范围之外**：
1. **不从零手写原生 DWG 二进制解码器**：不重造 ODA 或 LibreDWG 轮子，把工程精力集中在索引、渲染、拓扑与 Agent 协议层。
2. **不做 60FPS 浏览器 WebGL 在线 CAD 编辑器**：`cadpeek` 是无头后端与 AI Agent 工具包，不承担交互式画图软件职责。
3. **不在 Linux 上暴力逆向破解天正（TArch）私有二进制对象**：统一通过外部 `t3-conv` 桥接或代理图形消费，不在核心代码库内维护脆弱的私有格式逆向逻辑。
4. **不内置庞大静态国家/行业规范合规规则树**：`cadpeek` 只交付高置信度的几何真值、表格、语义拓扑与差分事实，规范条款推理由上层领域引擎或大模型完成。
