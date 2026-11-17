# ADR 0111：单列非自增主键更新

日期：2026-11-12。状态：已实施有限子集。

固定 MO 源码 [`pkg/sql/plan/build_update.go::buildTableUpdate`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_update.go) 先建立更新的查询投影，再构造写计划；[`pkg/sql/plan/build_dml_util.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_dml_util.go#L3001) 为更新的旧主键和新主键分别构造锁。当前实现依赖 redb 单写事务而没有 MO 分布式锁或执行计划，复用已有行键编码、有限扫描、事务和二级索引写集，不复制其内部架构，也不添加依赖或存储格式。隔离 MO 4.2.8 / Connector-J 的实际对照显示，批量交换两个主键成功；新主键与未修改行或另一新键冲突、二级唯一键冲突时整条语句失败且保留旧数据；普通与预处理更新以及回滚均可用。所测多列赋值引用的是更新前行，匹配但值不变的更新仍报告影响行数。镜像与固定源码是否同版 **Unverified**。

沿用锁定的 [redb 4.5.0 事务](https://docs.rs/redb/4.5.0/redb/struct.WriteTransaction.html)作为原子写入组件；行键与索引分别由现有存储和索引模块维护。已有 [redb / SQLite 实验](../../experiments/README.md#3-本地事务是否要先自研-wal)提供组件对比，但不证明完整故障模型。SQLite 3.53.3 的内存表实测 `UPDATE t SET id=3-id` 在两个主键交换时触发唯一约束，而上面的 MO 探针成功；因此不能直接以 SQLite 的默认约束行为替代 MO 的整句校验。[两侧输入输出](../../compatibility/results/2026-11-12-primary-key-update-probe-macos-arm64.json)记录该差分。

以旧行集计算并暂存完整的新行集，在任何持久写入前验证所有新主键、未修改行和二级唯一索引；键交换允许，冲突保留语句先前状态。行和二级索引在同一事务中一起提交或回滚。所有单表 UPDATE 的赋值均从原始行求值，匹配但未改变的行也计入影响行数；这是对原先从左至右赋值和只计实际变化的行为的兼容修正。隔离 MO 在 `+08:00` 会话下对 TIMESTAMP 冲突显示 UTC 值，现有索引和主键路径均采用这一所测行为。语句取消、写集上限和错误注入仍服从现有边界。此次只实现已有 BOOL、整数、DATE、DATETIME、TIMESTAMP 单列主键中非自增字段的更新；自增列改值需要同时处理独立 sidecar 计数器，继续明确拒绝。复合主键、外键、UPDATE JOIN、完整转换、全部错误码、完整影响行数和分布式并发语义仍未完成；主键置 NULL 的错误码与所测 MO 不同。真实断电、满盘和完整迁移回退尚未验证。[原 case 和差分](../mo-regression.md#2026-11-12-非自增单列主键更新阶段回归)。

## 2026-11-14 后续扩展：VARCHAR 与复合主键

上一段的“复合主键未完成”仅描述原实施阶段。后续实现保留同一主键 owner：CREATE 与 ALTER ADD PRIMARY 按声明顺序绑定一个或多个组成列，拒绝未知、重复和 NULL 列；VARCHAR、浮点、DECIMAL、BINARY 及复合主键与既有单列数值主键共用 INSERT/UPDATE 唯一性、二级索引和目录语义。扩展主键使用带类型及长度信息的持久行键，不使用哈希；旧单列数值主键保持原行键和点查/存储序优化，扩展键不套用这些优化。

包含扩展主键的新表或 ALTER 结果使用格式 v65，旧读取器继续由版本门闩拒绝。ALTER ADD PRIMARY 先校验已有行的 NULL 和重复键，再于同一 redb 事务中更新目录、行键和二级索引；故障及崩溃恢复测试覆盖提交前后。该扩展没有实现 DROP PRIMARY、`mo_indexes` 虚拟目录、索引 COMMENT、多操作 ALTER 或视图 nullability 的同步迁移，完整主键/索引 DDL 仍未验收。[实现边界与同候选验证](../mo-regression.md#2026-11-14-varchar复合主键与索引-ddl-共同机制)。

## 2026-11-14 后续目录补充

`mo_indexes` 已由 [ADR 0071](0071-relation-catalog.md) 的单来源虚拟目录补充，只解除上一节对应的目录缺口。DROP PRIMARY、索引 COMMENT、多操作 ALTER 和视图 nullability 同步迁移仍未实现，完整主键/索引 DDL 仍未验收。v65 主键行键及最低格式不变；只有持久化 `mo_indexes` 表级授权使用独立的 v66 reader gate。[实现边界与同候选验证](../mo-regression.md#2026-11-14-mo_indexes-单来源只读虚拟目录)。

## 2026-11-14 后续扩展：原子主键替换

固定 MO `build_alter_add_primarykey.go` 在目标 `CopyTableDef` 上依次执行 DROP/ADD PRIMARY，`compile/alter.go` 在 copy 前检查 NULL 和重复键。Rust 保留同一主键 owner，仅接受有序 `DROP PRIMARY KEY, ADD PRIMARY KEY (...)`，在现有 redb 事务内完成旧行预检、类型化 rekey、二级索引重建和目录提交。单独 ADD 的 1068 及无主键表替换的 1091 保持明确语义，其他多操作顺序继续拒绝。

最终 `96ed07b1…` 候选的 `secondary_index_alter.sql` 以 58/0 零忽略通过，两份主键/索引守护保持通过；17 项集成守护和故障矩阵覆盖回滚、重启及提交前后失败。最大格式保持 v66，完整 ALTER、单独 DROP PRIMARY 和视图 nullability 全量迁移仍未验收。[逐行证据与验证限制](../mo-regression.md#2026-11-14-dropadd-primary-原子主键替换)。

## 2026-11-15 后续扩展：独立 DROP PRIMARY

上一节的“单独 DROP PRIMARY 未验收”仅描述该候选。固定 MO `DropPrimaryKey` 对单列只清除 Primary，对复合主键删除隐藏 cpkey，随后清空 Pkey；原列 `NotNull` 保留。Rust 没有物理 cpkey/fake 列，`Schema.primary` 与隐藏行 ID 已分别承担目录和存储职责，因此在同一 `alter_primary` 中增加清空主键的状态转换：旧行改写为追加段连续隐藏 ID，二级索引仍由 `prepare_reshape` 完整校验，`primary_id` 随空主键清除，目录、行和索引在一个 redb 事务内提交。无新持久字段或格式，最大格式保持 v66。

独立命令复用 ALTER 所有权/权限、SQL PREPARE/EXECUTE、临时表明确拒绝及既有故障检查点。最终 `21d9ac06…` 候选的 `alter_table_add_drop_primary_key.sql` 为 239/26/0/0/0，相对上一候选解除 31 个失败行且无新增失败；两份目录守护日志逐字不变。`composite_primary_key` 6/6、ALTER 故障/强杀矩阵 1/1、`relation_catalog` 8/8 通过，覆盖回滚、重启、重复旧主键、二级唯一索引、目录和原子重加。接受的是有界独立 DROP 子范围；大语句 DDL、多操作 ALTER、视图 nullability 全量迁移、完整 ALTER、真实断电/满盘和全部旧 reader 恢复矩阵仍未验收。[逐行证据与验证限制](../mo-regression.md#2026-11-15-独立-drop-primary-key-主键状态转换)。

## 2026-11-17 后续扩展：自增列显式更新

首节的“自增列改值继续拒绝”仅描述原实施阶段。普通单表、排序单表、JOIN、多目标及 UPDATE FROM 现在复用同一主键替换与原子索引写路径，并由自主 sidecar 推进显式自增高水位；显式零保持、NULL 拒绝、ODKU 和非常量 NULL 自动生成的边界见 [ADR 0134](0134-auto-increment-update.md)。主键与唯一索引冲突仍保留整句原子性，已推进的序号不随行业务回滚。
