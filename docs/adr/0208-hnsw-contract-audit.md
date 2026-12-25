# ADR 0208　D-12 HNSW 兼容契约与存储边界

2026-12-25，审计决定，暂缓实现。基线 `794b9e78`。沿用[阶段 D](../roadmap.md)、[事务 IVFFlat](0153-transactional-ivfflat.md)和[回填发布约束](0207-ivfflat-training-publication.md)。

## 需求与证据等级

[固定 MO](../../upstream/matrixone.toml) 的 [vector_hnsw.sql](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/pessimistic_transaction/vector/vector_hnsw.sql) 和同目录 _async、_f64、_f64_async 四组原例证明兼容需求。空表先建、存量建图、更新后检索和重建都在范围内。仓库未找到独立的应用调用或召回、时延、数据规模目标。不能据此决定只支持内存图或接受异步漏读。

以下 MO 路径均相对 f964de9b。原例的 .result 是上游预期。D-12 初审未运行固定服务，D-12a 实测见下节。初审错误码按 pkg/common/moerr/error.go、mysql_error_define.go 和 pkg/frontend/util.go:855 推导，未知 MySQL 码改发 MO 自身码，实际网络包和错误先后待验。

## D-12a 固定服务取证（2026-12-25）

继续暂缓。基线 `ca2a1b0e`。从固定提交独立构建，Darwin arm64、Go 1.25.7，二进制 vcs.revision 与固定 SHA 一致，vcs.modified=false，运行时 git_version() 为 f964de9。证据在本单工作树 `target/d12-hnsw-mo-visibility/`。以下为合成数据实测，覆盖范围内优先于 D-12 源码推断。

| MO 操作 | 普通查询 | SQL PREPARE | 二进制预处理 |
| --- | --- | --- | --- |
| SET experimental_hnsw_index=1 | 成功 | 准备 20301 | 准备 1064 |
| 开启后简单、带 M/EF/OP_TYPE、ASYNC 建索引，REINDEX、加列、删索引、删表 | 成功 | 执行成功 | 执行成功 |
| M=0、负 EF_SEARCH、EF_CONSTRUCTION 表达式、capacity、超过 uint64 的 M | 1064 | 准备 1105 | 准备 1064 |
| 非法 op_type、无主键或 INT 主键 | 20101 | 准备 20101 | 准备 20101 |
| 大写值 VECTOR_L2_OPS，存量建图 | 20101 | 执行 20101 | 执行 20101 |
| 多列、同列不同名、同名、错维插入 | 20105、20105、1061、20301 | 准备期同码 | 准备期同码 |
| TRUNCATE | 清空 | 执行清空 | 准备 1064，原 6 行仍在 |

以上错误均为 HY000。混合大小写关键字、可选等号和重复 M 可用，M 8 M=12 最终为 12。失败建索引样本未见新索引或新活动任务。详见 ddl.csv、control.out 和 failure.out。

- F32/F64 各测四种距离，每种八个形状，三入口共 192 对查询。相同路径的三入口结果、列定义及错误阶段一致。对照用 `BY RANK WITH OPTION 'mode=force'`。普通 EXPLAIN 显示 DESC 保留原计划，本例 FORCE INDEX 和 IGNORE INDEX 都仍选 HNSW。未逐条跟踪预处理内部算子。升序六行含 NULL 时索引只返回五行，精确排序含 NULL。无过滤 LIMIT 2 OFFSET 2 可返回空集，精确有两行。查询错维在执行期报 20301，精确负内积报 20101。
- **距离值差异**。两种宽度下 `inner_product([8,2],[1,1])` 的索引排序投影为 −9，强制精确和无索引均为 −10，与负点积手算一致。L2、余弦还观察到精度差。见 math.csv。无业务召回率或延迟目标。
- **提交与自读**。默认启动的会话变量显示 REPEATABLE-READ，mo_transactions 实际为 Pessimistic/RC。同步建图期间另一会话六次采样均未选图，返回后首次样本选图。B 插入 4、更新 3、删除 1，事务内和提交后初期均漏 4 且 3 返回旧距离。提交后 1.311 秒仍旧，1.814 秒首次观测一致。A 自写后精确可见、索引漏读，回滚后两者一致。
- **旧快照**。独立 Optimistic/SI 实例中，B 提交且新读追平后，A 旧快照的精确结果仍为旧行。两次复测中，三种入口均观察到旧快照下 HNSW 将当前 [8,0] 行关联为旧分数 2，精确路径与手算均为 8，并漏掉旧快照可见的 id 1。见 repeat.out 第 65–70、147–152 行。该差异不能用近似召回解释。旧读期间 REINDEX 后还观察到新读返回旧距离，DROP 后 A 提交前仍见旧计划，提交后不再选图。
- **异步窗口**。存量 ASYNC 返回后已见任务且水位为 0-0，选图返回空集。8.877 秒仍空，9.728 秒首次观测三行齐全。另一组在空窗提交增删改，提交后 1.810 秒首次观测追平。断连回滚、并发 DROP、禁用开关导致重建失败、重新建图及同库正常重启见 asyncv.out、failure.out、late.out、after.out。时间是客户端采样点，不能外推为上界。

mors 只读对照复用上一轮同代码服务，三入口拒绝与无索引精确路径不变。以上 MO 差异不作为应复制的行为，不计为 mors 匹配或已修复缺陷。未授权实现、依赖或持久化变化。

## SQL 与参数（D-12 源码推断）

- pkg/frontend/variables.go:3715 和 pkg/sql/compile/ddl_index_algo.go 的 handleVectorHnswIndex 检查 experimental_hnsw_index，默认关闭，未启用预计 20101/HY000。示例为 `SET experimental_hnsw_index=1` 后 `CREATE INDEX vi USING HNSW ON t(v) M=48 EF_CONSTRUCTION=64 EF_SEARCH=64 OP_TYPE 'vector_l2_ops'`。也有内联 KEY 和尾部 ASYNC。
- pkg/sql/plan/build_ddl.go:2891 要求真实有符号 BIGINT 主键，隐式键或类型不符走内部错误 20101。单列 VECF32 或 VECF64，同列不能再建 HNSW，多列、标量及同列重复走 20105/HY000。区分同名索引、缺列与类型错误。vector_hnsw.result:43–61 覆盖保留字加引号、缺表、缺列和重复。
- pkg/sql/parsers/dialect/mysql/mysql_sql.y:8238、8325 与 mysql_sql_test.go:3462 支持混合大小写及可选等号。M 控制连接数，EF_CONSTRUCTION 和 EF_SEARCH 分别控制插入和搜索宽度，均为索引选项。要求正整数字面量，重复正值合并时后赋覆盖。显式零、负数、表达式、占位和未知关键字预计解析失败，若为 ErrParseError 则 1064/HY000。超 int64、与其他合法索引选项混用、具体上界和重复项线上行为待验。
- pkg/catalog/secondary_index_utils.go:343 与 pkg/sql/colexec/table_function/hnsw_{create,search}.go 将缺省数值交给 USearch。golang/lib.go、c/lib.cpp 和 include/usearch/index{,_dense}.hpp 推导 M/构建/搜索为 16/128/64。省略与显式 0 不能混同。op_type 默认 vector_l2_ops，校验时转小写但保存原值，查询比较严格，非法值走 20101。全大写能解析不证明能建图或命中。
- hnsw_max_index_capacity 为单模型容量，默认 1000000，允许 1–5000000000。hnsw_threads_build/search 默认 0，范围 0–1024。三者与实验开关均可动态设全局和会话值，容量并非 CREATE 的 capacity 参数。未见同名 ef_search 会话覆盖契约。
- pkg/container/types/array.go 的数组上限 65535，非有限文本、二进制及超大维度实际拒绝阶段待测。hnsw_create 跳过 NULL，分宽度检查维度，建图错维走内部错误。原例 117 行查询错维为 invalid input，预计 20301/HY000。相同向量不同主键必须保留，不能按距离去重。

## 查询与可见性

pkg/vectorindex/metric/types.go 和 pkg/sql/plan/apply_indices_{vector,hnsw}.go 的 prepareHnswIndexContext 限定单排序键、可取得的 LIMIT、匹配列与操作族，通常形如 `ORDER BY l2_distance(v,'[1,2]') ASC LIMIT 5`。参数需能定位列和查询向量，另有受限 JOIN 参数路径。不能推广到任意 JOIN、子查询、包装表达式或动态绑定。

| SQL 表达式 | 规划匹配与限制 |
| --- | --- |
| l2_distance、l2_distance_sq | 都匹配 vector_l2_ops，内部平方 L2。vector_l2sq_ops 虽在 USearch 映射中，严格匹配可能不选。投影分别验证根值和平方值 |
| cosine_distance | vector_cosine_ops，距离升序。零范数与 NULL 单测 |
| inner_product | vector_ip_ops。pkg/sql/plan/function/func_binary_test.go:4997 两种宽度预期负点积，ASC 对应最大点积。validateVectorIndexSortRewrite 禁止 DESC 改写，内部得分不直接投影 |

`LIMIT 5 BY RANK WITH OPTION 'mode=force'` 禁用向量改写。未证实 FORCE INDEX 能强制 HNSW 或 IGNORE INDEX 覆盖所有路径。DESC、选项不符等保留原计划。精确路径 stabilizeExactVectorSort 有条件补主键，不能承诺 ANN 同距稳定。

hnsw_search 按模型取候选，pkg/vectorindex/hnsw/search.go 的 Search 合并堆。model.go 的 Search 返回 float32 分数，不能代替原 SQL 元数据或 F64 精度。基表保留过滤，按主键内连接，按表函数分数排后应用 LIMIT/OFFSET。有过滤时常量 K 可扩大取数，无过滤分支直接传 limit，深分页、强过滤和缺失 NULL 可能少行。空模型返回空候选。没有发现量化召回保证。改变搜索宽度可能改变近似集合，不能改变权限、快照或过滤。验证需比较精确对照、重复行、列类型、距离、错误和各入口执行计数，召回率另计。

## 生命周期与发布阻塞

- buildHnswSecondaryIndexDef 建 metadata 和 storage 两张内部表。pkg/vectorindex/hnsw/types.go 映射精度，build.go 的 NewHnswBuild、Add、CloseAndWait 负责并发构建，model.go 的 SaveToFile、ToSql、LoadIndex 管理分块与校验。默认 DDL 先运行 genBuildHnswIndex 再注册从当前开始的任务，ASYNC 重新注册包含存量的任务。前台建图错误随 DDL 返回。
- pkg/sql/compile/iscp_util.go 的 always async 指后续维护。pkg/iscp/index_consumer.go 的 runHnsw 经 index_sqlwriter.go 的 HnswSqlWriter 驱动 sync.go 的 Update、Save，错误交消费任务。sequentialUpdate 插入 Add，更新 Remove 再 Add，删除 Remove，保存后清缓存。任务注册成功不证明增量已可见。回表可剔除旧键，无法补回未入图的新近邻。
- vector_hnsw.result:76–108、144–163、209 有 ALTER TABLE ... ALTER REINDEX ... HNSW、TRUNCATE、改列、删索引和删表上下文。pessimistic_transaction/clone/clone_in_alter_table.result:119–133 仅证明混合索引 ALTER 原例，不能推断独立 CLONE、改表名、DROP INDEX 单独语法或任务随身份迁移正确。并发 DROP、取消、失败重建与恢复均待实测。
- **阻塞**。照搬双表和变更捕获任务将新增持久化与异步发布协议。mors 即使只保存图目录也需审查序列化 IndexAlgorithm 和版本。未批准任何持久表、格式、迁移、事务发布、权限或 Go/C ABI 变化。若格式变化须先单独批准、更新 ADR 与唯一 STORAGE_FORMAT_VERSION，旧库和降级拒开提示重建。用独立合成库验证损坏、强杀和故障，回退仅切回原程序及未改动的原库，不原地迁移。

## mors 实测与职责

在 Linux arm64 Docker 中以基线 debug 服务和 go-sql-driver/mysql 运行原例 49、50、53 行及合成对照。20 组 CREATE INDEX 或 SELECT 分别通过普通查询、SQL PREPARE 和二进制预处理。准备成功均继续执行，核对列名、数据库类型、行及错误，未比较所有协议标志或绑定参数。

| 输入 | 三入口观察 |
| --- | --- |
| 原例带 op_type、简单 HNSW、F64 简单建索引 | 1235/0A000，预处理在准备期拒绝 |
| 带 M 和 EF、重复 M、M=0、capacity、EF_SEARCH 表达式、ASYNC 样例 | 1064/HY000，预处理在准备期拒绝，无法推导参数语义 |
| 无索引 F32 距离升序 | BIGINT、DOUBLE，距离 NULL、1、5、5，重复行保留。指定二级键和 OFFSET 后平方距离为 25、25 |
| F64 负点积升序、过滤加 force、JOIN 包含 IN 子查询 | 分别得 −5、−3，id 4，以及 id 1、2。F32 另核对 cosine_distance |
| F32 查询错维 | 20101/HY000，准备成功执行失败。与 MO 上游有图样例的错误阶段尚不可等同比较 |
| 同会话最近行 | 事务内新行 5，回滚后 4 |

普通协议下两个 SET 和 ALTER ADD INDEX 返回 1235，SHOW CREATE 仅见主键，DROP 不存在的 h 返回 20101。NaN 插入报 20101，65536 维 DDL 报 1235。后续查询可继续。这里是无图精确 SQL，未发生 HNSW 回退或命中。无新增 MO 匹配、增强、缺陷修正或回归判定。

下列路径相对 crates/kernel/src。只复用已存在的职责。

1. sql/normalize.rs 的 normalize_index_option_tokens 与 sql/classify.rs 的 classify_with_index_options 提取选项和命令。schema.rs 的 apply_index_algorithm 拒绝未知算法。types.rs 的 Index、IndexAlgorithm 已序列化，无图变体。engine/relation_catalog.rs 的 index_rows 负责 mo_indexes 投影，无图状态。
2. engine/session_execute.rs 保留租户、角色及关系授权与事务分派。Go 入口和 ABI 不变。写路径 write/execute.rs 负责建删目录和回填，write/guard.rs 涉及建表，write/stage.rs 调 indexes::write_column → prepare_column_ivfflat → ivfflat::prepare_write → ivfflat::apply。没有 indexes::prepare_write。仅修改 indexes::apply 会漏普通列写。snapshots.rs 另走 prepare_column，write/alter.rs 涉及 prepare_reshape 和 cleanup_index，表范围清理与 remove_tenant 都要覆盖。TRUNCATE 保留质心的策略不能用于图。
3. vector.rs 的 decode、coerce 及有限性与 4096 维限制、vector_ops.rs 的类型和 vector_metrics.rs 的标量距离可复用。execute/physical/scan.rs 调 ivfflat::plan，plan_search、scan_candidates 使用簇和条目，特殊 NULL 顺序另见 execute/compile/select.rs。ROUND 等精确路径、probe_limit 和 LISTS 不能解释成图参数。新候选入口只能在 execute 列批路径，证明命中和负对照需真实计数。
4. [集成测试](../../crates/kernel/tests/integration/ivfflat.rs)的 Fixture 与 sql 可复用列存建表、过滤补齐、双精度、重复值、事务、目录、重启和损坏用例结构。engine/cancellation_tests.rs 和 write 故障子进程验证取消退款、写锁与发布。它们没有验证图连通性、删除后召回、模型换代或异步落后。真实客户端需另起服务，三入口逐项比较。

## 新职责与不可越过的条件

- 图专属状态需要明确的构建者、节点与行版本映射、邻接边和墓碑管理、只读搜索状态、代际发布与校验责任。不能把簇条目、裸主键、文件名或进程全局缓存当图版本。未证明用途前不设通用接口。
- 建图只能读取同一事务的授权视图。写者在锁内准备私有图及目录，完整检查后与基表同事务提交。先发布目录会暴露半图，先改共享图会泄漏未提交写。提交读只见一致版本，旧 RR 固定旧代，自读须覆盖增删改及保存点，否则走同视图精确扫描。并发写需串行或拒绝冲突。DROP、重建与重命名不能复用旧身份，旧读释放前不得回收，CLONE 需独立身份。回滚、断连、取消丢弃未发布状态。
- 必须验证索引与列权限，候选按租户、表和快照限定，从原视图回表复验全部 WHERE、JOIN 和授权条件后排序分页。拒绝跨租户遍历与越权计数。强过滤可能使有限候选全落空，即使回表也无法补齐。未证明等价的形状保留精确查询，未知选项或未支持 DDL 继续显式拒绝。
- 通过事务 workspace_charge 和实例预算为建图、更新、临时边、序列化与双代共存预留，常驻图需跨事务独立持有实例额度。搜索用 batch/lease.rs 的 Budget、Reservation 覆盖访问集、堆和回表列批。N 个槽、D 维、M 连接，按 F32 和 32 位邻居、底层 2M 估算仅向量与底边约 N×(4D+8M) 字节，百万槽 D=768、M=16 约 3.2 GB。F64 向量翻倍，另加上层边、键、锁、碎片、墓碑与线程副本。删除不能按活行退费，重建需重读存量且可能同时保留两图。
- 无可证明上界时建图必须拒绝，不能依赖通用 execute/spill.rs 自动溢写随机图。搜索可在开始前选精确路径。临时文件如有须按语句持有，成功、失败、取消和重启均核对残留。限制在现有 CPU 许可内，未证明并行前单线程。参照 D-11b 每至多 64 次距离或边访问检查取消，长向量与分块 I/O 另设边界并实测延迟，不能只在外部调用前后检查。
- 小预算 1037/HY001、取消 1317/70100 后需验证释放与会话继续，先前显式事务写仍需自行回滚。断连重连。engine/session_execute.rs 的致命存储错误须停用 Engine、重开核账。在图写、目录写、提交前后注入失败和强杀，对比基表、目录、图校验和与行版本只能全旧或全新，损坏拒开。均为验收条件，尚无图实现证据。

## 外部实现与依赖决策

[DuckDB VSS 0583923](https://github.com/duckdb/duckdb-vss/tree/0583923f6e549634eb657e007bf9f3b23ec3e2f3) 的 README 和 src/hnsw/hnsw_index_plan.cpp 限 FLOAT[N]，磁盘库需打开实验持久化。hnsw_optimize_scan.cpp 限制可改写形状，支持特定过滤。hnsw_index_physical_create.cpp 用 CreateHNSWIndexLocalState 收集局部数据、锁下合并、完成后持久化。hnsw_index.cpp 管理链式块。可借鉴局部状态与发布时机。README 指出图驻内存，检查点整体序列化，重启按需整图加载，删除需压实或重建。其过滤近似、内存和恢复条件不能证明 mors 的 F64、预算或事务安全。

只审计 MO 实际选择的 [USearch 9fd6b011](https://github.com/unum-cloud/usearch/tree/9fd6b0115dcdd0016e037fb5335f36824dd02090)。go.mod 固定该绑定，thirdparties/Makefile 引用 2.25.3，未证明打包内容逐字节相同。候选 Cargo.toml 与 LICENSE 为 Apache-2.0。隔离 Cargo metadata 解析 Linux arm64 默认特性，剔除 dev 边后含自身 25 包。cxx 和 cxx-build 1.0.206，numkong 7.8.7。声明均非空，含 Apache-2.0、MIT 双选、Zlib、Unlicense 或 MIT，unicode-ident 另要求 Unicode-3.0。保留许可及适用声明，未审完原生打包物、NOTICE 与其他平台。镜像缺 cargo-deny，元数据初筛不构成准入。项目 Cargo 清单及锁未变。

rust/lib.rs 对 Index 手工声明 Send/Sync，reserve_capacity_and_threads 需预留并发槽。不能推出 remove、搜索、扩容、序列化与析构可任意并发。include/usearch/index_dense.hpp 记录版本、维度、度量、槽与 free_keys_，主版本检查不提供事务和崩溃一致性。删除释放键槽不保证归还图内存。load 与借用 view 必须区分，映射或 view_from_buffer 的底层数据必须活过索引及最后读者。原生分配、内部线程、单次建搜不可控取消区间和 C++ 错误传播均未证明满足现有边界。**不引入依赖，不直接落原生文件**。

## 再评审入口

先取得固定提交服务的可复现实验、真实调用方给出的召回及新鲜度目标。以四组原例对照禁用改写路径，三入口覆盖参数、索引提示、跨租户、强过滤、绑定、同距、深分页和写后读。用两会话区分旧快照、未提交、自读、提交到任务完成的窗口，再验证删除、重建、断连、重启与故障。没有证据前不拆实现任务。同步内存图无法单独满足持久 DDL 和重启契约，先放开语法会造成假成功。保持现有拒绝与精确查询，不启动后台框架，不改 IVFFlat。
