# ADR 0078：有界分组和聚合执行基础

日期：2026-11-12。状态：Rust 内核实现与定向测试；官方 JDBC 原文件已执行但聚合文件未通过。不是 MO 聚合兼容通过声明。

## 证据与选择

固定 MO 源码 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的原始 1009 份 case 中，334 份文本使用 `count(`，191 份使用 `group by`，有重叠，不能作为通过收益。旧全量首差 998 份中 641 份是连接失败，不能分解成独立 SQL 缺陷。当前代码 `sql.rs::classify` 原不接受 GROUP BY/HAVING，`bind.rs::validate_expr` 只绑定标量函数，`query.rs::select` 逐行投影；这是可以直接核实的共同前置缺口。补齐统一聚合路径，后续 SUM/AVG、连接、类型和 spill 仍在完整目标内。

实际查看的参考：

- MO `pkg/sql/plan/function/list_agg.go` 中 COUNT/STARCOUNT/MIN/MAX 注册：COUNT 返回 int64，MIN/MAX 保持输入类型；`pkg/sql/colexec/aggexec/count2.go` 的 CountStar 与 CountColumn 路径区分所有行和非 NULL 行。采用结果语义，不搬运 Go 执行框架与槽位优化。
- 官方 `test/distributed/cases/function/func_aggr_count.test` 与 `.result`：空表 COUNT=0、COUNT(expr) 忽略 NULL、DISTINCT、GROUP BY/HAVING 和 BIGINT metadata 是明确验收输入。现有类型、连接、EXPLAIN、SUM 和 metadata 缺口仍使完整文件不可能由本阶段单独覆盖，未改原文件。
- SQLite 源码（本机 Cargo 缓存 `libsqlite3-sys-0.39.1/sqlite3/sqlite3.c`）`countStep/countFinalize`（136342/136358 行）、`minmaxStep/minMaxFinalize`（136382/136437 行）：空输入 COUNT=0、极值为 NULL、跳过 NULL 并保留输入值。采用这种累加器模型；不采用 SQLite 的动态类型顺序或允许裸列的聚合行为。
- 已锁定依赖 sqlparser 0.53.0 `src/ast/visitor.rs::VisitorMut`、`src/ast/mod.rs::Function` 与 `query.rs::GroupByExpr`：复用结构化 AST 访问、参数和分组表达，不另写 SQL 字符串 parser。复用标准库 BTreeMap/BTreeSet；没有新增依赖或通用算子框架。
- DataFusion 尚未在本阶段嵌入或实验，适配收益为 Unverified；不因名称成熟便引入另一个类型、存储、授权和预算 owner。

## 执行与边界

聚合仍由 Rust 拥有。`engine/view_query` 先在当前目录快照判权并解析现有视图/系统目录，`query::select` 从同一快照取行；`aggregate` 对 WHERE 后输入分组及累加，将组键/聚合值替换为仅内部可见的列，再复用原有标量投影、HAVING、排序和 LIMIT。绑定拒绝未分组列，防止空输入、LIMIT 0 或 prepare 绕过校验；COUNT/MIN/MAX 可嵌入支持的标量表达式。分组名大小写和括号归一化不修改字符串字面量。

支持 COUNT(*)、COUNT(expr)、单参数 COUNT(DISTINCT expr)、MIN/MAX、标量组键、GROUP BY 别名/位置、ORDER BY 别名/位置、HAVING 中直接的组键及聚合表达式。无 FROM 的聚合输入是一行。NULL 同组；COUNT 跳过 NULL，浮点正负零为同一去重键。DISTINCT 极值不需要另存去重集合。分组、去重和极值使用当前标量比较与字节字符串规则，完整 MO collation 仍缺失。

禁止嵌套聚合、WHERE/GROUP BY 内聚合、未分组列、向量组键/去重/极值、多个 COUNT DISTINCT 参数、窗口/FILTER/有序集合修饰符；SUM/AVG 后续增加的有限路径见 [ADR 0098](0098-numeric-aggregates.md)。HAVING 的投影别名和无分组/无聚合的 HAVING 尚未实现。裸 GROUP BY/ORDER BY 参数显式拒绝，防止现有字面量参数绑定把运行时值误当列序号；表达式内参数保持现有绑定。仅支持已实现的单表查询形状。

每个查询的组状态和 COUNT DISTINCT 树键按节点/容器保守费用及字符串长度限制至 4 MiB；扫描仍受原有 16 MiB/行数预算，结果/排序另有原有 4 MiB 预算。这些不是精确进程 RSS 上限。扫描、逐输入行和组输出均检查取消。超限返回 1037，不返回截断的成功结果；取消返回 1317。暂不 spill，本 ADR 明确登记有界拒绝的阶段行为，不提升为架构目标中完整 spill 的完成。

不更改磁盘格式、最低 reader v45、C ABI、Go 协议或凭证。CREATE VIEW 拒绝持久化新分组/聚合 SQL，避免旧 reader 无法解析新定义却没有格式门禁；对现有视图做外层聚合仍复用原授权路径。未来持久聚合视图必须配套格式升级及旧 reader/崩溃测试。

## 验证与未完成

`crates/kernel/tests/aggregate.rs` 验证空表、NULL、重复、过滤、分组、HAVING、别名/位置、嵌入表达式、prepare/参数、非法形状、正负零、事务回滚/重启、真实身份授权及撤权、资源拒绝和取消。默认门禁、失败及跳过情况见 CHANGELOG 和回归文档。

2026-11-12 受限环境中全部 72 领域启动尝试均被 `listen tcp 127.0.0.1:0: bind: operation not permitted` 阻塞，1009 份文件未进入 JDBC 比较。解除限制后，30 份历史守护文件重新比较，之前通过的八份全部保持通过；COUNT/MIN/MAX 三份官方原文件均实际比较但仍失败，统计和根因证据见[回归记录](../mo-regression.md#2026-11-12-聚合阶段恢复执行)。`SELECT COUNT(NULL)` 已确认结果值为 0，但字段标签及 JDBC precision 与官方预期不同：当前宽度为 20，官方为 64。未修改原始预期，全量结果仍须单独执行。

## 2026-11-26：有界列批分组

固定 MO `pkg/sql/colexec/group/exec2.go::Group.prepareGroupAndAggArg` 为组键和聚合参数准备向量求值器，`Group.buildOneBatch` 使用 `Itr.Insert` 的分组 ID 和聚合器 `BatchFill`，具体实现可见 `pkg/sql/colexec/aggexec/count2.go` 和 `sumavg2.go`；上游 Apache-2.0。Rust 单表普通查询在已有同视图批扫描和过滤选择向量入口，将直接列组键规范化为既有 `EqualityKey`，按输入批生成组 ID，再按原输入顺序调用现有聚合状态。支持已绑定且可在批上求值的 COUNT、DISTINCT、MIN、MAX、SUM、AVG 和 ANY_VALUE；NULL 分组及数值结果类型沿用现有语义。只在整个聚合完成后输出；若逻辑状态或临时 ID 预算耗尽，丢弃尚未输出的状态，从相同事务视图重扫并使用现有外部聚合与 spill 预算。取消和其他错误直接返回，不重试。此路径不改变磁盘格式、事务发布、ABI 或依赖；直接列以外组键、未编译表达式、GROUP_CONCAT、顺序分组和不支持的扫描仍走既有入口。尚未实现 MO 的批式 spill 协议或通用表达式向量化。关闭批遥测时扫描及聚合入口不采集耗时。

## 2026-11-26：有界 JOIN 输入列批

固定 MO `group/exec2.go::Group.Call` 从子算子取得批，`buildOneBatch` 使用 `group/types2.go::evaluateGroupByAndAggArgs` 产生向量并将 `Itr.Insert` 的 group ID 交给聚合器；`group/helper.go::{spillDataToDisk,loadSpilledData}` 分桶并合并聚合状态，`hashjoin/spill.go::{shouldReSpill,rebuildHashmapForBucket,scatterBatchToFiles}` 根据构建预算递归分桶。Rust 此增量不复制源码或移植该 spill 协议：正常 JOIN 对确定性的只读存储表 INNER 子树，在顶层存储批探测命中且预算允许时，以探测向量位置和构建行位置直接收集列，完成完整 ON 后传入 WHERE 选择向量及已有 group ID 聚合。组键仍限直接列，聚合参数仍使用既有批支持，状态更新逐行。构建侧可以为多级 JOIN 子树；中间 JOIN 输出、主键查找、外连接及其他上游不提供此产批契约。

仅完整聚合成功后输出；遇到上游行式输出或组状态预算 1037，丢弃中间状态并在同一只读视图重跑原 JOIN 和既有外部聚合，继续使用已有 spill 预算及清理。取消和其他错误返回。JOIN 扫描/构建、临时列批和聚合各有既有逻辑预算，未形成统一请求级内存配额；无通用云端批 spill、非直接组键或完整 MO 算子框架。复用相同排序和 LIMIT owner；不改变事务发布、持久格式、ABI 或依赖。实际覆盖和官方结果以 RESULT 为准。

## 2026-11-26：派生关系上的 JOIN 列批分组

固定 MO `pkg/sql/colexec/projection/projection.go::{Prepare,Call}` 对子批逐表达式求值并维持行数；`group/types2.go::evaluateGroupByAndAggArgs` 与 `group/exec2.go::buildOneBatch` 将这些向量和插入得到的 group ID 交给聚合状态。上游为 Apache-2.0；此处采用算子交接机制，未复制其 Go 实现。

Rust 在已授权并绑定的非横向派生 SELECT 上，仅为确定性的存储表 INNER 子树传递实际匹配列批：中间哈希 JOIN 以子批位置和构建行号枚举重复项，完整主键探测从同一视图读取目标行，二者均复核完整 ON；WHERE 再产生选择，支持的直接列、常量、定点运算与 EXTRACT 逐值写入派生结果向量。完整输入行仅用于残余和 ON 的现有求值，不转置为输出批。外层对直接列组键和既有批聚合状态使用 group ID，HAVING、排序和 LIMIT 仍由现有查询 owner 处理。完整聚合前不输出；上游行式输出、不支持形状或预算耗尽时丢弃状态，从同一视图交回原 JOIN 和外部聚合；取消及其他错误继续返回。写事务、外连接、复杂或非确定性投影、派生表内部排序/限制及其他未准入形状不使用此链。各算子的有界费用仍分别计算，不是统一请求预算；未移植 MO 通用云端批 spill。无磁盘格式、事务发布、ABI 或依赖变化。Q9、双会话和官方回放的实际证据及未完成项见本阶段 RESULT。

## 2026-12-02：冷块并行分组扩展

只读冷块聚合沿用有界轮次和目录顺序归并，最多八个直接列组键可使用整数、文本或 DATE；组表按键副本、变长载荷、容器与累加器计费。有符号整数加减乘树逐节点检查溢出；Decimal 加减乘树及其中的整数子树仅在可由既有窄定点算术计划精确执行时准入。任何无法安全求值的并行尝试均丢弃并从同一视图重跑。每块保存精确和及最小、最大前缀，局部或归并溢出均回退，AVG 只在最终阶段舍入；浮点 SUM/AVG 不进入该路径。预算不足可按现有调度减并发重试，最终状态超限则回退。冷块、归并和热行阶段沿用取消检查和原快照，不改变存储格式。

## 2026-12-12 单表全局计数的执行分析

固定 MO 在 base_binder.go 将 COUNT(*) 绑定为 starcount(1)，在 query_builder.go 调用 RewriteCountNotNullColToStarcount。仅对直接读取列存表的全局计数，在列名与类型绑定成功后，非空列可与星号共用逐行计数器。可空列继续检查 NULL。不得把此推断用于外连接补空行。

首批 EXPLAIN ANALYZE 接受单列存表、单个 COUNT(*) 或 COUNT(直接列)，允许经过正常绑定的 WHERE，排除全文检索、分组、去重、子查询、连接和修饰符。沿原 SELECT 鉴权并在同一读视图执行，返回绑定后的聚合说明、实际耗时和聚合输出行数。准备阶段仅绑定。执行失败原样上报。普通 EXPLAIN 仍不执行。无持久化格式或恢复路径变化，可撤回分类与计数改写。

## 2026-12-26　HashAggregate 的 COUNT(DISTINCT) 工作状态

本节替代上文对向量化 COUNT(DISTINCT) 超过 4 MiB 即拒绝的决定。固定 MO f964de9b 的
[计数实现](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/aggexec/count2.go)
按组记录参数。固定服务与 DuckDB 2.0.1 实测，单组 32,768、32,769 和 65,536 个不同整数均返回对应数量。
mors ad77428a 每个整数计 128 字节，第 32,769 个即报 1037。结果只有一个整数，限制的是工作状态。

借鉴 DuckDB [DistinctAggregateData](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/operator/aggregate/distinct_aggregate_data.cpp)
为 DISTINCT 单独组织联合键。整条输入先 GROUP BY 分组键和参数再 COUNT 可以处理单项查询，但会改变同层 SUM、COUNT(*) 的重复次数，多套去重参数也不能共用一个这样的分组。改在每个 AggTable 内以稳定的状态下标代表分组与聚合项，再联合规范化参数。保留原始分组，跳过 NULL 参数，每个新键仅递增对应计数。普通聚合仍处理原始行，沿用原扫描、事务视图、空集和 HAVING 处理，不重算参数。

每张 AggTable 的去重键合计按 4 MiB 驻留阈值计费，初始扫描还受建表时可用预算的一半限制。键、分区读写缓冲及记录工作区向 Budget 预留估算空间。第一次无法接纳新键后冻结驻留集合，继续过滤命中，未命中的值和下标写入 HashPartitions。同键总进同一分区。输出组前释放集合，逐分区以新哈希种子重复去重，计数归回原下标。分区递归沿用深度保护和共享溢写额度，资源不足显式失败，取消与错误由所有权析构释放。代价是多组共享阈值可能更早写临时文件。其他 DISTINCT 聚合、结果大小、存储格式和协议不变。

[宽键集成测试](../../crates/kernel/tests/integration/aggregate.rs)原先要求 70 个约 62 KB 的文本键报 1037。固定 MO、DuckDB 和当前实现均返回 70。该测试改为核对精确计数，同时在同一数据上用 GROUP_CONCAT(DISTINCT s) 验证不可溢写的状态仍报 1037，保留取消与会话复用检查。COUNT(DISTINCT) 自身预算耗尽和磁盘配额失败由[物理执行测试](../../crates/kernel/src/execute/physical/tests.rs)单独覆盖。

### 重复键与分区完整性补修

独立验收在两个各含 35 个约 60 KB 文本键的组上发现，最后一个键重复 4,473 次就可能耗尽共享的 256 MiB 配额。只记上一个键不能处理交错重复，另存完整键集合则会重新引入无界状态。参考 DuckDB [LookupGroups](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/aggregate_hashtable.cpp) 的哈希筛选和完整键复核，使用有界桶目录定位分区内的记录。哈希仅用于筛选，完整槽位和规范化参数相同才跳过写入。目录与写缓冲共享原有空间，冲突时可能增加随机读取。单个分区的偏移受共享临时空间上限约束。临时记录将原 8 字节槽号拆为 4 字节槽号与 4 字节前驱偏移，转换检查溢出。每层每个非驻留联合键只写一次，保留回放计数与原有限额。

截断完整记录和只留下部分长度头都曾使 300,000 静默变为 299,999。读记录时只在记录边界接受 EOF，聚合分区必须读足写入时记录的行数，失败返回 1105/HY000 并释放资源。临时文件不跨查询复用，不改变持久格式。
