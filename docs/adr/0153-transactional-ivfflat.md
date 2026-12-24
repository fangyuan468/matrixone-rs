# ADR 0153：事务性 IVFFLAT 存储、目录与候选搜索

- 日期：2026-11-19
- 状态：Confirmed

## D-11　距离外层有 ROUND 时保留精确排序（2026-12-25）

固定 MO `f964de9b` 的 `pkg/sql/plan/apply_indices_vector.go::buildVectorSortContext` 读取排序表达式或别名指向的投影函数。`apply_indices_ivfflat.go::prepareIvfIndexContext` 按该函数名匹配 `pkg/vectorindex/metric/types.go::DistFuncOpTypes`，其中没有 `round`。普通升序默认 NULL 在前，见 `pkg/sql/colexec/order/order.go`。固定 MO 实机和修后 mors 的对照见[能力矩阵](../compatibility.md#d11-ivfflat)。

mors 曾递归剥掉 ROUND，导致 `ORDER BY round(l2_distance(v,'[0]'),1) LIMIT 3` 先按原始距离取候选。对向量 `[1]`、`[10]`、NULL 回填两簇时，探测一簇只剩第一行。即使探测全部簇，也找不回没有索引条目的 NULL。历史读取还会误套直接距离的 NULL 后置规则。

当前和历史读取共用 `ivfflat::distance_expression`，只认去括号后的直接距离函数。ROUND 包装的排序键交现有列批执行器求值、排序和分页，别名同理。仅投影做 ROUND、排序仍用直接距离时继续允许 IVF。回退可能扫描更多行，沿用原查询预算和取消机制。没有改变训练、存储格式、事务、权限、ABI 或协议。下文旧存储版本与迁移步骤仅记录历史决策，当前单一格式规则见[架构](../architecture.md)。

### D-11 并发和取消证据复核

旧版两个辅助探针把所有写入都当作必须立即成功。旧日志 `concurrent-after.log` 和 `cancel.log` 均在重启前 panic，退出 2。旧审计只核对回放和部分客户端输出，遗漏了这两项。修正限于[验收探针](../../scripts/d11_probe.go)和[证据审计](../../scripts/d11_evidence.py)，保持 `b31ed46f` 的生产行为。

- [事务实现](../../crates/kernel/src/engine/session_transaction.rs)的 `supports_staged_dml` 排除了这里的向量表写入。第一个写事务持有写许可时，第二个写者即使插入不同主键仍会超时。只接受此次 INSERT 的 `1205/HY000` 和锁等待消息。回滚第二个事务，分别让首个写者提交（retry）或回滚（concurrent），重新开始第二个事务并提交同一 INSERT。
- 断连前先让另一会话在 REPEATABLE READ 下建立读快照。持写许可的连接在带 SLEEP 的查询中正常断开（disconnect）或重置 TCP 连接（cancel）。该写事务结束后，另一会话首次原生写入发现写入代次已改变。[错误构造](../../crates/kernel/src/types.rs)和实测均为 `1235/0A000`，消息为 `native write requires a current REPEATABLE READ snapshot`。只在该 UPDATE 检查此错误，回滚并重开事务，要求从断连到重试写成功不超过 2 秒。回滚重试写，再查直接距离与 ROUND 顺序，重启同一临时库再次核对。
- 扫描预置取消、查询断连和重启回读分别验收。断连测试没有测量训练内循环的取消延迟，也没有验证在线重建。详见[本次复验记录](../mo-regression.md#2026-12-25-d-11-ivfflat-排序回退)。

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 使用 `pkg/vectorindex/ivfflat/` 的质心、entry 与 probe 搜索机制，`pkg/sql/colexec/table_function/ivf_create.go` 和 `ivf_search.go` 负责建索引与候选读取。`pkg/vectorindex/metric/types.go` 将 `l2_distance` 和 `l2_distance_sq` 都映射到 `vector_l2_ops`，IP 的索引距离在 `distance_func.go` 中使用负内积。Matrixflow 在向量列上创建 IVFFLAT，通过 `information_schema.statistics` 与 `mo_catalog.mo_indexes` 判重，并要求 `CREATE TABLE LIKE` 保留可表示的索引定义。

mo-rust 已有 VECF32/VECF64、标量距离函数、事务性 Schema 与普通二级索引，但没有 IVFFLAT 持久 owner。直接复用普通二级索引会把向量编码、质心训练及近似候选语义混入唯一键/B-tree 约束，因此需要独立的同事务存储和搜索边界。

## 同一事务内在新列存表上建索引

MOI 的工作流索引在一次租户事务内创建向量表、查询目录、创建 IVFFLAT，再写向量。对本事务刚创建且尚无已提交目录的表，建索引复用现有事务视图回填先前写入的行。索引定义、质心、条目、SQL 目录和列存初始 schema 随同一事务发布。只有验证身份、空的已提交前像及未发布的初始 schema 后才能更新该初始定义。已发布的 schema 仍由现有 DDL 路径管理。

固定 MO 先统计索引列的非 NULL 行数。少于 LISTS 时使用编号 1 的默认簇，已有行和后续插入均能检索。目录视图 STATISTICS 通过 mo_indexes 和列目录连接，每个逻辑 IVFFLAT 对应三个同名行，EXPRESSION 均为 NULL。SHOW INDEX 继续显示逻辑索引及其参数。

## 决策

2026-11-26 post/force 增量：根单表 `mode=post` 在选定 probe 簇和安全距离范围上先生成有界 ANN 候选，再由同一事务视图回表并复验完整 WHERE、排序及 LIMIT；关系条件存在时，对字面量 LIMIT 按固定 MO 的分桶规则扩量。上游 `pickVectorLimit` 读取排序节点 LIMIT，OFFSET 留在外层排序，故 post 的候选预算使用该 LIMIT。`mode=force` 禁用 IVF 计划，交原 SQL 执行器。NULL 向量没有 entry，对 nullable 列仅在距离范围或必要 `IS NOT NULL` 可证明排除 NULL 时使用 post 索引，否则回退原 SQL。固定 MO 的 `rank_opt` 接受 `fudge_factor`，但 `parseRankOption` 和 IVF 搜索不读取它，本树同样不把它作为倍率。仅支持根单表、pre/post/force 和该选项，auto、其他选项与复杂查询明确拒绝；索引不适用或预算超限仍沿既有精确路径。参考固定 MO `pkg/sql/plan/apply_indices_ivfflat.go`、`apply_indices.go`、`query_builder.go` 与 `pkg/vectorindex/ivfflat/search.go`（Matrix Origin Apache-2.0，未复制代码）。不改变索引格式、权限或事务 owner；候选不保证完整召回。

2026-11-26 距离范围增量：对普通排序或 `mode=pre`，从顶层 AND 提取与未包装的排序距离调用完全相同、右侧为数值字面量的 `<`、`<=`、`>`、`>=`。选定 centroid 的 entry 在有限堆截断前以原 SQL 表达式及向量宽度求值，完整 WHERE 仍在回表后复验；其余关系条件仍按原预过滤规则处理，不安全形态回退。探测之外的候选仍有 ANN 召回边界，不改变持久格式或事务边界。参考固定 MO `pkg/sql/plan/apply_indices_vector.go::getDistRangeFromFilters`、`apply_indices_ivfflat.go`，Matrix Origin Apache-2.0，未复制代码。

2026-11-26 关系候选增量：在现有同事务视图和内存预算内，`mode=pre` 的身份预过滤扩大到确定性的列与字面量 `IN`、`BETWEEN`、`IS NULL`、`IS NOT NULL`、`NOT` 和 AND/OR 组合，三值逻辑复用 SQL 表达式 owner；完整谓词仍由执行器复验。列之外、非字面量和其他表达式仍回退。MO 参考 `pkg/sql/plan/apply_indices_ivfflat.go::prepareIvfIndexContext` 与 `pkg/vectorindex/ivfflat/search.go::Search`，Matrix Origin Apache-2.0，未复制代码。不改变索引布局和事务规则；距离范围下推和 GLOBAL ScopeBoth 仍未完成。

2026-11-26 pre 候选增量：固定 MO `pkg/sql/parsers/dialect/mysql/mysql_sql.y::rank_opt`、`pkg/sql/plan/apply_indices_ivfflat.go::prepareIvfIndexContext` 和 `pkg/vectorindex/ivfflat/search.go::getBloomFilter/Search` 控制过滤与探测；小于等于 100 个关系键直接读取索引 entry，大集合先按 probe 选 centroid，再在 entry 读取时过滤身份，原 WHERE 和距离排序仍复验。当前仅接收简单列与字面量比较合取、根 SELECT 的单个 `mode=pre`；其他谓词回退 SQL 路径，其他 rank 选项拒绝。`probe_limit` 会话默认 5，范围 1..80000。固定 MO 删除旧 preload 路径，`ivf_preload_entries` 会话值仅保存。GLOBAL 设置暂拒绝；本增量不改变持久布局或事务、权限 owner。参考 Matrix Origin Apache-2.0 源码，未复制代码。

### Schema、身份与目录

`Index` 增加 `lists`、`op_type` 和两个 IVFFLAT 内部目录 ID。`USING ivfflat` 支持 `LISTS n`、`LISTS=n` 和 `OP_TYPE '...'`，默认分别为 1 与 `vector_l2_ops`。只允许一个向量列、非 UNIQUE、每列最多一个 IVFFLAT；接受固定 MO 的 L2、L2 squared、IP、cosine 和 L1 操作类型。普通、UNIQUE 与 FULLTEXT 索引继续走原 owner。

每个主索引保留自身 relation index ID，并分配 centroids、entries 两个内部 ID；`mo_indexes` 因而投影 metadata、centroids、entries 三条记录，参数均来自真实 Schema。`information_schema.statistics` 只投影用户主索引，`SHOW INDEX` 和 `SHOW CREATE TABLE` 使用同一参数。`CREATE TABLE LIKE` 清除源索引及内部 ID，目标通过既有对象分配器获得独立身份，不复制行或 IVFFLAT entry。

### v69 事务存储与 IVF 物理布局 v2

数据库 v69 起启用事务 IVFFLAT。布局 v2 由 `ivfflat_centroids_v1`、`ivfflat_entries_v2` 和 `ivfflat_locations_v2` 三表共同标记。键按租户表键、逻辑 index ID、固定宽度 centroid ID、行身份排序。value 保留 little-endian centroid ID 与 f32/f64 向量，行定位表由省略 centroid 的 entry key 指向唯一簇，保证 DML 可以按行定位。NULL 无 entry 或定位记录。空索引保留 centroid sentinel 1。

打开 v69–v79 的旧布局时，在已有 Immediate 启动事务内逐条将 v1 entry 转换为 v2 并建立定位表，再删除 v1。任一错误或提交前进程丢失都不能留下混用布局。库格式数字仍用于其他功能的最低版本门控。v2 通过 v1 表缺失让既有旧 reader 明确拒绝，避免旧 writer 按行键误写新布局。开库拒绝混合、缺失、定位与 entry 不匹配的布局。迁移覆盖同库的历史快照副本，并需要额外的临时写入空间。

回填、普通 DML、reshape、索引/表 DROP、TRUNCATE、快照 clone 与租户清理在原有事务内同步维护两张表。TRUNCATE 删除 entries 和定位并保留质心，DROP 一并删除质心。ROLLBACK 和故障恢复沿用同一原子边界。

### 训练、ANN 和谓词

非空回填从当前事务快照训练，沿用原 Go PCG、kmeans++、空簇重算及采样界限。候选搜索按现有质心顺序选择至多 5 簇，只访问所选簇的 entry 范围。有限堆按距离及旧 row-key 顺序保留最多 LIMIT+OFFSET 个候选。SQL 以同一读视图回表并重排。写事务需要嵌套读取时，先按既有候选读取预算收集候选行并释放 redb 行表句柄，再求值子查询。探测簇覆盖范围仍有近似召回边界。

包含 WHERE 时由普通 SQL 在同一视图先执行谓词，再做精确 Top-N，保留 SQL 的 OFFSET、NULL 与表达式语义。小集合可由已有主键访问路径缩小输入，普通谓词的最坏路径需扫描基表。MO 固定源码 `pkg/vectorindex/ivfflat/search.go` 按版本与簇过滤，并有小 PK 集合精确路径。pgvector v0.8.1 记录了有限后过滤可能不足 K，迭代扫描仍有预算。未来引入过滤感知 ANN 时，需要实证同视图、结果数量和召回，不恢复固定倍率后过滤。

首段过滤感知路径仅识别单列整数主键的有界常量 IN 集合，在同一视图按主键定位行并通过 IVF 行定位表读取对应候选，不受 probe 簇数限制。保留所有候选供原始谓词重检与精确排序，LIMIT/OFFSET 仍在排序之后；NULL 向量、候选不足、预算超限或无法证明键集合完整时回退普通精确路径。该路径不改变带 WHERE 的精确结果契约。

VECF32 的 L2 差值、平方和累加与开方结果保持 f32，再转 f64。标量函数和 IVFFLAT 共用 `vector::l2_distance_values`，VECF64 的 L2 标量计算使用 f64。请求平方 L2 时，选定簇内的候选以平方距离截断，避免 f32 开方舍入合并不同分数。NULL 查询参数和与索引列精度不同的显式向量参数由普通 SQL 求值，保留标量的 NULL 和类型转换语义。IP 的索引候选距离和外层表达式均沿用 MO 兼容的负内积语义。维度和非有限值在写入、查询参数及持久编码边界显式检查。

本块不新增外部依赖、spill 或 wire/ABI 能力。既有 16 MiB 扫描/写集预算和 100,000 行上限继续约束回填与候选；临时表 IVFFLAT、HNSW、完整 MO SAMPLE、运行时 PROBES 配置和完整向量索引优化器不在本块范围。

## 验证要求

集中测试必须覆盖非空回填、空索引事务内增量、显式 DDL/DML 回滚、重启、UPDATE/DELETE/INSERT、DROP/TRUNCATE、LIKE 独立性、reshape、真实目录、f64、IP/cosine、L1 回退、维度错误、官方 12,503/12,000 行 Top-N，以及 v69 缺表、降版、损坏格式与 v1 → v2 升级的故障和进程强杀。故障注入与强杀在建索引、DML 和 DROP 的 entries/catalog/commit 检查点验证目录、行、entries 与质心的原子恢复。

旧 reader 实测须登记与源码版本对应的二进制身份。v68 reader 应报版本不支持，能够读取 v69 及之后旧布局的 v1 reader 应报 IVFFLAT 物理布局元数据缺失。两个条件测试分别使用 `MORS_OLD_BINARY` 与 `MORS_IVFFLAT_V1_BINARY` 的绝对路径，并验证拒绝后当前 reader 仍能打开 fixture。跳过条件测试时，旧二进制拒绝仍待实测。

交付时使用同一冻结 `bin/mors` 串行回放 `vector_ivf.sql`、`vector_ivf_f64.sql`、`vector_ivfflat_committed_search.sql`、`vector_ivfflat_inmem_search.sql` 和 `metadata/information_schema_statistics.sql`，逐行记录新增/丢失成功、错误块变化与保留失败。最终命令、退出状态、哈希和限制登记到 `CHANGELOG.md`、`docs/compatibility.md`、`docs/mo-regression.md` 与机器审计。
