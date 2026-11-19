# ADR 0153：事务性 IVFFLAT 存储、目录与候选搜索

- 日期：2026-11-19
- 状态：Confirmed

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 使用 `pkg/vectorindex/ivfflat/` 的质心、entry 与 probe 搜索机制，`pkg/sql/colexec/table_function/ivf_create.go` 和 `ivf_search.go` 负责建索引与候选读取。`pkg/vectorindex/metric/types.go` 将 `l2_distance` 和 `l2_distance_sq` 都映射到 `vector_l2_ops`，IP 的索引距离在 `distance_func.go` 中使用负内积。Matrixflow 在向量列上创建 IVFFLAT，通过 `information_schema.statistics` 与 `mo_catalog.mo_indexes` 判重，并要求 `CREATE TABLE LIKE` 保留可表示的索引定义。

mo-rust 已有 VECF32/VECF64、标量距离函数、事务性 Schema 与普通二级索引，但没有 IVFFLAT 持久 owner。直接复用普通二级索引会把向量编码、质心训练及近似候选语义混入唯一键/B-tree 约束，因此需要独立的同事务存储和搜索边界。

## 决策

### Schema、身份与目录

`Index` 增加 `lists`、`op_type` 和两个 IVFFLAT 内部目录 ID。`USING ivfflat` 支持 `LISTS n`、`LISTS=n` 和 `OP_TYPE '...'`，默认分别为 1 与 `vector_l2_ops`。只允许一个向量列、非 UNIQUE、每列最多一个 IVFFLAT；接受固定 MO 的 L2、L2 squared、IP、cosine 和 L1 操作类型。普通、UNIQUE 与 FULLTEXT 索引继续走原 owner。

每个主索引保留自身 relation index ID，并分配 centroids、entries 两个内部 ID；`mo_indexes` 因而投影 metadata、centroids、entries 三条记录，参数均来自真实 Schema。`information_schema.statistics` 只投影用户主索引，`SHOW INDEX` 和 `SHOW CREATE TABLE` 使用同一参数。`CREATE TABLE LIKE` 清除源索引及内部 ID，目标通过既有对象分配器获得独立身份，不复制行或 IVFFLAT entry。

### v69 事务存储

新增 redb 表 `ivfflat_centroids_v1` 与 `ivfflat_entries_v1`，最大存储格式从 v68 升至 v69，ABI 14 和 feature bits 31 不变。entry key 由租户表键、逻辑 index ID 和真实 row key 组成；value 保存 little-endian centroid ID 及 f32/f64 向量。NULL 不产生 entry。空表或空索引使用 centroid sentinel 1，后续增量写入无需伪造质心记录。

独立 `CREATE INDEX` 先分配 ID、校验重复定义并准备回填，再在同一 redb 写事务中初始化格式、写 entries/centroids 和 Schema。普通 DML、批处理、reshape、DROP INDEX、DROP TABLE、TRUNCATE 与租户清理由现有索引 changes 统一携带 IVFFLAT delta。TRUNCATE 删除 entries 并保留质心；DROP 同时删除两者。显式 ROLLBACK、语句错误、故障注入和进程强杀均依赖同一事务边界，不设置旁路提交。

打开数据库时核对 v69 与两张表的同时存在性，并校验质心 JSON、向量有限性、entry key 和基础编码长度；旧格式或损坏格式明确报错。较早 reader 由既有最大版本检查拒绝。

### 训练与搜索

非空回填从当前事务快照读取真实行，训练质心后按最近质心写 entries。训练复刻已核实的 Go PCG、kmeans++ 初始化、空簇重算和迭代边界；L2 squared 用于分配。当前最多取前 `max(lists*50,10000)` 个非空样本，未复刻 MO 的全部 `SAMPLE` 策略，因此不承诺大表质心逐值一致。

查询只对单个距离排序、带 LIMIT 的支持形状选择 IVFFLAT。probe 数为 `min(5,lists)`；候选先按索引距离排序并截取，再恢复 row-key 顺序交外层过滤、标量距离求值和 Top-N。带过滤时使用有界候选放大，避免把全局 Top-N 误当成过滤后的完整结果。L2、IP、cosine 使用对应索引；L2 squared 按固定 MO 匹配 `vector_l2_ops`。L1 只接受建索引，搜索回退既有精确扫描。DESC、聚合、DISTINCT、临时表及未识别形状继续走原查询路径。

VECF32 的 L2 差值、平方和累加保持 f32，再转 f64 开方；标量函数和 IVFFLAT 共用 `vector::l2_distance_values`。VECF64 使用 f64。IP 的索引候选距离和外层表达式均沿用 MO 兼容的负内积语义。维度和非有限值在写入、查询参数及持久编码边界显式检查。

本块不新增外部依赖、spill 或 wire/ABI 能力。既有 16 MiB 扫描/写集预算和 100,000 行上限继续约束回填与候选；临时表 IVFFLAT、HNSW、完整 MO SAMPLE、运行时 PROBES 配置和完整向量索引优化器不在本块范围。

## 验证要求

集中测试必须覆盖非空回填、空索引事务内增量、显式 DDL/DML 回滚、重启、UPDATE/DELETE/INSERT、DROP/TRUNCATE、LIKE 独立性、reshape、真实目录、f64、IP/cosine、L1 回退、维度错误、官方 12,503/12,000 行 Top-N，以及 v69 缺表、降版和损坏格式。故障注入与强杀在建索引、DML 和 DROP 的 entries/catalog/commit 检查点验证目录、行、entries 与质心的原子恢复。

交付时使用同一冻结 `bin/mors` 串行回放 `vector_ivf.sql`、`vector_ivf_f64.sql`、`vector_ivfflat_committed_search.sql`、`vector_ivfflat_inmem_search.sql` 和 `metadata/information_schema_statistics.sql`，逐行记录新增/丢失成功、错误块变化与保留失败。最终命令、退出状态、哈希和限制登记到 `CHANGELOG.md`、`docs/compatibility.md`、`docs/mo-regression.md` 与机器审计。
