# ADR 0127：INSERT 冲突更新的顺序暂存与唯一键共同语义

- 日期：2026-11-16
- 状态：有界单机机制已实现；官方验收以当日兼容性记录为准。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_constraint_util.go` 将 `INSERT ... ON DUPLICATE KEY UPDATE` 重写为候选行与旧表唯一列的 JOIN，并在唯一列集合中检查更新目标；更新主键或唯一键目标列返回 `do not support update primary key/unique key for on duplicate key update`。`pkg/sql/plan/build_insert.go::buildInsertOnDuplicateUpdatePlans` 将冲突结果接入更新计划。

`pkg/sql/colexec/onduplicatekey/on_duplicate_key.go::resetInsertBatchForOnduplicateKey` 按输入顺序维护批内冲突映射：新冲突更新暂存旧行，后续候选可再次命中该暂存行；不同旧行的唯一键冲突返回重复键错误。`pkg/sql/colexec/multi_update/types.go::addInsertAffectRows` 在 UPDATE 动作中对主表替换行计数，因此新插入、冲突更新及值未变化的冲突更新各计 1。

此前 Rust 的普通 INSERT 只检测主键与唯一索引重复并失败，没有冲突更新状态，也不接受 `VALUES(column)` 候选行引用和 `INSERT ... SET`。

## 决策

`write.rs::DuplicateState` 在既有 redb 写事务内按候选行顺序处理冲突。暂存行表同时代表持久旧行的最终替换和本语句新插入行，暂存唯一键映射覆盖尚未写入 redb 的新行。全部输入成功后才序列化最终行，并继续通过既有 `indexes::prepare/apply_prepared`、二级索引校验和统一写入预算；错误不会留下本语句的部分行变更。

普通列表达式读取冲突旧行，`VALUES(column)` 经 AST 转换后通过现有 `OuterScope` 读取当前候选行。UPDATE 与冲突更新共用目标列、表达式及类型转换绑定。`INSERT SELECT` 复用现有来源物化后进入同一冲突状态机。SQL 与二进制 PREPARE 均提前绑定更新表达式并拒绝主键或唯一键目标列。

无主键表允许由非 NULL 唯一键冲突触发更新；有显式主键时，主键冲突优先作为更新目标，主键未冲突而二级唯一键冲突指向同一行时也更新该行。多个唯一键指向不同旧行仍返回 1062，任一唯一键列含 NULL 时不产生该键冲突。自增仍在冲突处理前分配，失败冲突可留下序号间隔。

2026-11-20 第 101 块的独立空实例实测确认，Matrixflow 当前 `matrixone:4.2.6`（镜像 ID `14a5c1e88bf1`）会对 saga 的“自增主键无冲突 + `(saga_id,step_index)` 复合唯一冲突”更新既有行，也会更新普通显式主键表的单个二级唯一冲突；固定 MO revision 的官方 `on_duplicate_key_edge.sql` 则明确期待这些形状返回 1062。这是已核实的版本语义差异，本块按 Matrixflow 实际依赖调整同一 `DuplicateState` 冲突选择，不添加 saga 表名或语句特例。4.2.6 对跨不同旧行的多个唯一冲突选择定义顺序的首个冲突，Rust 本块保留固定 MO 的 1062 边界；4.2.6 探针的冲突更新 affected rows 为 2，Rust 继续沿用上述固定 MO 每替换行计 1 的既有合同。

`sql.rs` 仅对 `INSERT ... SET` 增加前缀解析适配，将其构造为真实的单行 VALUES `Insert` AST；普通 INSERT 继续使用 sqlparser 0.53 原路径。规范 SQL 保留 `ON DUPLICATE KEY UPDATE`，其他冲突子句继续明确拒绝。

无新增依赖、ABI、wire、spill 或存储格式变化，最大格式 v67，ABI 14，feature bits 31。

## 与 MO 的具体差别及边界

MO 使用计划 JOIN、隐藏唯一索引关系、向量 batch 和 MultiUpdate 管线；Rust 直接扫描现有 `secondary_indexes_v1` 项并维护行式暂存状态，没有移植这些物理计划与存储结构。Rust 的索引格式、行键和事务提交 owner 保持不变，本块也不引入多写者或分布式锁。

本块接受主键、普通及复合唯一索引、连续多行冲突、NULL、候选行表达式、INSERT SET/SELECT、SQL/二进制 PREPARE、回滚和语句原子性的已验证子范围。分区表、`ON UPDATE CURRENT_TIMESTAMP`、完整 EXPLAIN、动态 SQL 变量来源、外键与完整 INSERT 冲突语法仍由各自能力块负责；这些边界不把所选官方文件的级联失败记作冲突更新机制已通过。
