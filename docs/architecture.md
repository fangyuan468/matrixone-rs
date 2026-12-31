# mors 架构

mors 用一个进程提供 MySQL 协议服务。Go 负责客户端连接，Rust 负责数据库内核。替代目标是应用可以按[固定版 MatrixOne](../upstream/matrixone.toml) 的外部契约使用 mors。**当前是单机实现，尚未达到全面替代条件。**

**主线地基审计结论。** Go/Rust、C ABI、事务 owner、列批执行和 RocksDB/MOBJ 存储边界已经固定。S-01 已拆完 `sql.rs`、`write.rs` 与 `engine.rs`，内核顶层模块依赖环已清零（`scripts/code_inventory.py` 同步守护顶层与关键子模块无环边界），查询路径已接入统一前端词法路由（`sql/frontend.rs`）、逻辑计划优化器（`execute/compile/logical.rs`）与 Debug 锁序检查（`lock_order.rs`）。当前中底层大文件集中在 `storage/column_engine/*`、`expr.rs`、`storage.rs` 与 `rocks.rs`。开发地图、风险和证据边界见[基础架构审计](architecture-foundation-audit.md)。

| 想知道什么 | 从哪里读起 |
|---|---|
| 一条查询如何执行，数据如何提交 | 本文的查询与事务路径 |
| 下一步做什么，什么条件下算完成 | [开发路线与验收](roadmap.md) |
| 修改某个行为应从哪个文件开始 | [代码导览](code-layout.md) · [Go 与 Rust 接口](native-api.md) |
| 某项能力在哪个版本通过了哪些测试 | [兼容矩阵](compatibility.md) · [开发门禁](development-gates.md) |
| 为什么采用这套设计 | [架构决策索引](adr/README.md) · [历史归档](archive/README.md) |

## 单机执行架构

图示包含 [A-4 统一查询执行入口](adr/0200-single-query-executor.md)与[绑定、优化和物理生成](adr/0222-bound-query-and-workers.md)。

```mermaid
flowchart TD
    Client["MySQL 客户端"] --> Go["Go 网关 · 协议、认证、会话"]
    Go --> Bridge["internal/kernel ↔ mors-bridge · C ABI 15.3"]
    Bridge --> Session["Rust Session · SQL、授权、事务视图"]
    Session -->|查询| Compile["绑定列、表达式和查询作用域"]
    Compile --> Logical["逻辑计划 · 裁剪列与下推条件"]
    Logical -->|执行或解释| Lower["生成物理算子、扫描掩码和共享状态"]
    Lower --> Batch["列批执行 · 扫描、连接、聚合、窗口、子查询"]
    Session -->|写入| Write["写集、约束、索引维护"]
    Write -->|查询来源| Compile
    Batch -->|列批读取| View["事务视图与列存"]
    Write --> View
    View --> Hot["RocksDB · 目录、索引、热增量"]
    View --> Cold["本地 MOBJ v2 · 不可变冷列块"]
```

### 一条查询走哪些步骤

1. 网关接收普通查询、SQL 预处理或二进制预处理。Go 负责连接身份、协议和权限策略，Rust 负责语句绑定、对象授权和事务中的可见性。只有 [internal/kernel](../internal/kernel/) 使用 cgo，只有 [mors-bridge](../crates/bridge/src/) 导出 C ABI。
2. Rust 会话确定库、参数、可见来源和事务视图。[查询编译器](../crates/kernel/src/execute/compile/)将列引用绑定到输入位置，按查询作用域生成和优化逻辑计划。准备阶段可以直接描述结果列。执行查询或生成 EXPLAIN 输出时才选择物理算子，只有执行查询会读取结果。A-04 在合入版本上对照三种入口的行值、列定义和错误阶段，并以独立内核计数确认准备阶段没有打开物理计划。覆盖样本见[审计报告](benchmarks/a04-b05.md#a-04)。
3. 执行器按列批传递数据。扫描、连接、聚合、窗口、集合、派生来源、视图以及受支持的子查询形状已接入。独立子查询和部分单层等值关联走 [SINGLE 与 MARK](adr/0197-unify-vector-executor-p3c1.md)。前者区分零行、一行和多行，后者保留集合比较的真、假和未知。单层确定性关联可按绑定后的外层依赖选择候选列批，在同一读视图和语句预算内复用普通 SELECT 子计划，覆盖聚合、HAVING 及每组排序切片。候选在首次消费时构建，复用限于本次执行。向量路径准备与执行共用列槽绑定，算术重载在编译时确定投影类型。覆盖范围见 [ADR 0198](adr/0198-unify-vector-executor-p3c2.md)、[ADR 0199](adr/0199-unify-vector-executor-p3c3.md) 和 [ADR 0200](adr/0200-single-query-executor.md)。
4. 关联比较在列批执行中可按绑定的依赖值运行候选分区。直接列比较可用现有等值或范围索引，表达式比较可在分区内部执行。可安全共享的内侧输入按语句复用，易变表达式按实际外行求值。可绑定的嵌套查询通过中间候选输入传递跨级列，父子物理计划共享候选读取上限。 [ADR 0199](adr/0199-unify-vector-executor-p3c3.md)
5. DML 的查询来源使用同一编译入口。写入和锁定读中的标量表达式按作用域槽调用已绑定的物理子计划。视图保留 DEFINER/INVOKER 授权上下文，锁定读从物理结果提取行身份。未实现的查询形状返回 1235 / 0A000。
6. Go 通过 `mors_call` 向 Rust 发送 JSON 请求。MySQL 普通查询和二进制预处理执行选用[自适应结果格式](native-api.md#c-094a-自适应结果) `typed_batch_or_json`。Rust 在单次执行中通过 `ColumnChunkView` 借用已选行和可见列，桥接层预编码批次。执行成功后按 SCHEMA、BATCH、STATUS、END 传输。Go 在回调内校验列视图并直接流式写出 MySQL 文本或二进制行，不再累积全量 `RowDatas`，复用 JSON 路径的字段构建和状态更新。无结果集或不支持的列沿用 JSON，取消或消费失败释放续批。单批同时限制整帧 8 MiB、每列 4 MiB、行及单元格各 1,048,576。C-09.4b 直出路径跳过 `Reply.rows`。中途遇到超限行时恢复已编码前缀，继续物化剩余行。等待 Fetch 时只持有帧和状态，不持有执行内存租约。
   原生调用默认结果仍经 JSON 帧返回 Go，显式 `result_format: "typed_batch"` 的窄 plain SELECT 和已 Prepare 的 prepared SELECT 使用同一 typed 帧与 fetch 生命周期，单帧上限 8 MiB。prepare 阶段继续走 JSON，prepared typed execution 固定使用 `prepare: false` 和 `prepared_execution: true`。还有结果时由同一会话继续 fetch。typed 帧按 `SCHEMA → BATCH* → STATUS → END` 返回（Go 解码器已支持 `ERROR` typed frame 类型 4），Go 恢复现有 Reply 状态。严格模式完整执行和预编码后才发布 SCHEMA，默认全局 128 MiB 待取内存配额仍生效，单个严格结果达到固定水位后才把超额尾帧写入既有私有临时溢写文件，默认进程级溢写配额为 256 MiB，共享配额不足仍直接报资源错误。每帧和每列限制不变。C-09.3b 的 plain 和 prepared typed SELECT 支持 Decimal（精度 1–76）、Date、DateTime、Timestamp、Time 和 Binary。保留零 scale、会话时区显示和二进制长度有无，原始字节还原为 JSON 整数数组。C-09.3a 支持boolean（含 NULL）、uint8/16/32/64、无显示精度的 float32/float、有符号整数、NULL、文本/VARCHAR、CHAR（0–255）、BLOB 和 JSON，C-09.3c 增加定长 VECF32/VECF64（1–4096 维）。Rust 按绑定类型写入 kind 12/13 和实际维度，Go 保留 SCHEMA kind 验证每一批，包括首批全 NULL 的结果。每批单列 payload 上限 4 MiB，适用于定长和变长列。严格 typed 模式拒绝上述范围外的类型，capability bit 仍未广告。C-09.0 JSON 基线、C-09.1a codec 契约、C-09.1b-1 plain SELECT 接入和 C-09.2 prepared SELECT 接入均保持默认 JSON、MySQL 网关协议、ABI、cursor 和 buffer 所有权契约不变。

### 绑定与物理算法

纯列映射允许裁剪普通派生表和无类型转换的 UNION ALL 分支。连接输出裁剪保留两侧键、所需列与行数。直接列的空值判断和整数比较可以下推到各分支的扫描，遇到 LIMIT 时保留原过滤顺序。六种比较符和一元文本函数分别由 [keys.rs](../crates/kernel/src/keys.rs) 和 [string_functions/unary.rs](../crates/kernel/src/string_functions/unary.rs) 提供公共实现。

同一语句共享列与参数身份、类型推导、逻辑语义及物理计划生成规则。准备和执行共用绑定结果的语义，执行期参数、快照和权限仍按各自有效期检查。同一执行器可组合多种物理算法。全表扫描、索引探测、哈希连接、范围匹配和分区排序可以在同一计划内组合。

### 代码调用链与职责 owner

普通查询从 `engine.rs` 进入 `sql::compile` 或 `sql::compile_for_session`，再由 `execute::route` 完成绑定、计划和物理执行。写入从 `engine.rs` 进入 `write::validate_prepare`、`write::execute` 或 `write::execute_staged`，由写层统一处理赋值、约束、索引、外键、列存发布和回滚。`engine.rs` 负责会话、事务准入和调用编排，不能复制一套 SQL 或写入语义。

S-01 的结构拆分只改变文件边界，不改变这条调用链。每个拆分任务都要先审查函数级互递归，再决定哪些函数必须内聚在同一子模块。

例如，查每位客户的最新一笔订单时，先识别外层客户键，在对应分区按时间和唯一订单号排序取第一条，再把结果交还每一条外行。不能对全部订单只取一条。相同依赖可以在确定、安全时复用，外行的重复次数必须保留。易变函数、短路分支、NULL 和锁定读分别验证，不能为省计算改变求值时点或锁范围。具体迁移顺序见[阶段 A](roadmap.md#stage-a)。

## 数据如何写入和读回

- **唯一布局。** [存储格式 91](adr/0192-single-column-engine.md) 统一持久表、CTAS 和会话临时表的列存路线。临时表使用私有内存 RocksDB。旧开发库格式不匹配时拒绝打开并提示重建。磁盘格式号 91 与冷对象编码版本 2 各自独立。打开和验证还核对[当前布局标记](adr/0220-binary-row-metadata.md)。命名快照只读 [MSH2 目录](adr/0180-column-named-snapshots.md)，时间点恢复只读当前策略和历史记录。
- **写入。** Rust 维护事务写集、约束、目录和索引变更。RocksDB 保存热增量、墓碑及元数据，冷列块写成本地不可变 [MOBJ](../crates/kernel/src/storage/column_engine/object.rs)。读取依赖已发布的目录与事务可见性，不能仅凭文件存在判断提交成功。格式或提交机制变化须验证崩溃恢复、故障注入和重开。
- **隔离。** 服务缺省使用 RC，持久数据按语句取已确认视图。显式 RR 在事务建立时固定 RocksDB 数据、目录和索引快照，暂存写叠加到同一读点。提交使用当前确认视图校验受影响的版本和约束。 [事务契约](adr/0203-service-repeatable-read.md)
- **并发。** 写者准入、行锁、ID 预留和提交可见性分别由不同模块负责。已有对象 ID 和号段接口。先测等待与同步次数，再决定是否改变分配和发布方式。提交结果未知时不能当作已回滚重试。

## 计算资源与索引

[调度器](../crates/kernel/src/execute/scheduler.rs)按进程级 CPU 许可限制并发，窗口排序和冷块扫描共用许可。物理扫描按冷块数限制执行路数，热表和单冷块走当前线程。首次需要并行执行时，[进程线程池](../crates/kernel/src/cpu_pool.rs)按上限创建常驻工作线程。每轮先尝试一次性预订所需线程，空闲线程不足时由调用线程继续执行。阻塞时归还 CPU 许可，任务结束后释放线程预订。有效上限取主机可用并行度与 `MORS_PARALLEL_WORKERS` 的较小值，未设置配置时默认使用 2，至少保留 1。冷存储并行入口直接读取同一个上限，避免执行调度器与存储路径各自计算 worker 数。这不代表整个进程只有该数量的线程。算子工作内存由 [Budget](../crates/kernel/src/batch/lease.rs) 计费，支持外部计算的算子可[溢写](../crates/kernel/src/execute/spill.rs)。[外排](adr/0221-execution-buffers.md)在文件读写缓冲之外，为编码暂存、每路最大序列化记录、解码堆首及读者槽位预留内存。执行器溢写目录与进程字节上限分别由 `MORS_SPILL_DIR`、`MORS_SPILL_MAX_BYTES` 配置。预算较小时缩小归并路数，无法容纳最小归并时返回资源错误。预算覆盖、临时文件释放和取消后会话可用性要分别验证。`exec_guard.rs` 仅用于测试。

C-08 的生产并行边界已经用独立场景验证。冷块扫描和 ORDER BY 的输入扫描可以复用常驻工作线程。[C-08.2e](adr/0204-multicore-morsel-scheduler.md) 允许顶层内存 Hash Join 在建表结束时按桶并行恢复重复键顺序。建表插入、probe、runtime filter、结果合并和 spill，ORDER BY 的排序主体，以及关联子查询的候选构建、依赖探测和结果合并仍在 producer 线程。并行范围、计划生成和资源约束见 [ADR 0222](adr/0222-bound-query-and-workers.md)。

**向量化执行**是计算数据的方式。**向量检索**是按相似度找数据的能力。两者共享事务视图和资源约束。普通订单查询同样使用列批。

| 检索方式 | 当前边界 | 后续验证 |
|---|---|---|
| 精确距离计算 | VECF32、VECF64 可计算距离并排序 | 用相同过滤条件和确定的并列规则产生召回基准 |
| [IVFFlat](../crates/kernel/src/ivfflat.rs) | 已有质心、倒排列表、增删改维护和候选搜索。匹配的单表距离升序加 LIMIT 才可能选中，过滤、类型和 NULL 也影响选择 | 减少 probe 可能漏掉近邻。验证召回、写后可见性和重开 |
| HNSW | [索引算法绑定](../crates/kernel/src/schema.rs) 尚未接入 | 阶段 D 验证建图、更新、删除、恢复、过滤与内存 |
| [全文索引](../crates/kernel/src/fulltext.rs) | 已有索引与查询子集 | 分开验收分词、评分、关系过滤、权限和向量混合查询 |

IVFFlat 建索引回填时，从事务视图取前 `max(50 × LISTS, 10000)` 个非空向量，至少 LISTS 个才训练。回填最多处理 10 万个非空向量，行键与原宽向量合计不超过 16 MiB。未训练时没有质心记录，后续写入始终用默认桶 1。已有质心时，跨簇更新会移动条目，质心保持不变。

回填还受事务和实例两级工作区限制。输入按原宽检查扫描上限，内存按展开后的 f64、复制样本、训练数组和回填写集分别计费。样本在训练后释放，行键和向量逐行释放，编码结果的预约保留到 apply 结束。BTreeMap 节点按估值计费，不能据此推算进程常驻内存。

质心、条目、行定位和目录共用写事务。显式事务内 DROP 再 CREATE 会更换索引身份，持有独占写许可。原 RR 快照仍能读旧候选。当前没有在线重建发布指针。训练与最近质心搜索从每轮扫描起点每 64 项检查会话取消，分配时每个样本重新计数。回填逐行构造写集，返回前复查。断连、停止计算和写许可释放各有独立时点。实测与后续选择见 [ADR 0207](adr/0207-ivfflat-training-publication.md)。

## 演进顺序与边界

| 阶段 | 核心决定 | 为什么放在这里 |
|---|---|---|
| A 执行统一 | A-4 已合入，查询路径审计通过，库内旧记录兼容待清理 | 三种 MySQL 入口共用查询执行器 |
| B 事务与并发 | 明确提交、读可见性和真正的可重复读 | 决定并行任务和索引能看到哪些数据 |
| C 单机计算 | 多核调度、资源、批量二进制通道、成本优化 | 先建立可以测量和复用的执行基础 |
| D 检索 | 完善 IVFFlat，增加 HNSW，优化向量与全文 | 共用一套权限、快照、计划和资源约束 |
| E 单机验收 | 固定 MO 能力、性能、恢复、存储格式与业务验收 | 确定单机可替代范围及未关闭差距 |
| F 分布式 | 单机验收达标后评审分布式专属实现 | 先验证单机契约，再引入跨节点故障模型 |

- **保留的设计。** 查询计算、事务与存储、持久日志和元数据各有职责。数据及目录的发布归现有事务与存储路径管理。MO 的 CN/TN/LogService 进程划分和磁盘文件互换均不属于兼容契约。[ADR 0002](adr/0002-local-and-cluster-topology.md)
- **当前单机机制。** 普通查询和 DML 查询来源共用列批编译入口。冷块与查询执行共用 worker 上限，算子使用 `Budget` 计费。事务快照约束目录和数据的读可见性，热增量和目录由 RocksDB 保存，冷列块采用本地 MOBJ。持久业务提交使用本地 WAL 同步，本地恢复依赖存储组件及已发布目录。未来副本多数确认须由复制协议定义。
- **后置实现。** 复制、分片路由、跨节点事务与调度在单机验收达标后评审。协议、组件和部署拓扑留待选型。禁止预建无调用方的接口，已撤下的 ADR 0184 原型及旧格式升级逻辑保持撤下。[阶段 F](roadmap.md#stage-f)
