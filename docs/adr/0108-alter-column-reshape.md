# 0108：单列删除和重命名

状态：有限子集已实施；完整 ALTER TABLE 及迁移回退仍未完成。

固定 MO 源码 [`pkg/sql/plan/build_alter_add_column.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_alter_add_column.go#L365) 中的 `DropColumn`、`handleDropColumnWithIndex` 和 `handleDropColumnWithPrimaryKey` 会调整索引和主键；[`pkg/sql/plan/build_alter_rename_column.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/build_alter_rename_column.go#L30) 中的 `RenameColumn`、`updateRenameColumnInTableDef` 会调整列和索引引用。隔离 MO 4.2.8 的 JDBC 实验还观察到：删除复合唯一索引的列时，剩余键重复会报错且不改变原表；删除单列索引的列会删除该索引；主键列删除后允许插入；嵌套通配视图随底表变化。镜像与固定源码是否同版 Unverified。

复用锁定的 sqlparser 0.53.0 的 `AlterTableOperation::DropColumn` / `RenameColumn`、现有数据库 ALTER 权限和 redb 写事务，不照搬依赖 MO 存储与分布式执行器的计划代码，也不新增依赖。与 [ADR 0070](0070-alter-table-add-column.md) 一样，参照 [PostgreSQL `src/backend/commands/tablecmds.c`](https://github.com/postgres/postgres/blob/master/src/backend/commands/tablecmds.c) 分阶段检查和改写的思路；本项目以现有有界扫描、原子事务处理，而非照搬其锁和表存储。删除列在首次修改前校验行、索引、唯一性、取消和资源上限；目录、行、索引和通配视图在同一事务变更。删除主键列时重建内部行身份及索引，避免旧主键最大值耗尽隐藏行身份。被移动自增列沿用 [ADR 0107](0107-stable-sequence-columns.md) 的稳定槽位，最后一个自增列被删除后不再引用原 sidecar 对象；不能在两个数据库之间假设原子事务。重命名仅调整目录及通配视图，不改独立计数器身份。原有行格式与索引格式不变；首次需要槽位时仍使用 v59 门禁，带连字符名称沿用原格式门禁。

本阶段只支持单个 DROP COLUMN 或 RENAME COLUMN，其他选项明确拒绝。显式引用旧列的视图保持原定义，查询可报错；通配视图依赖失配或名称冲突时明确拒绝。外键、复合主键、完整视图依赖和在线大表 ALTER 仍未实现。测试覆盖失败原子性、事务回滚、重启、v58 旧程序拒读、提交前后错误注入及进程强杀；缺失或多余索引条目不会在重建时被静默掩盖。真实断电、满盘、完整备份与迁移回退未验证。

## 2026-11-14 后续扩展：复合主键成员删除

固定 MO `handleDropColumnWithPrimaryKey` 只从 `Pkey.Names` 移除目标列，剩一列时保留该单列主键。Rust 最终按相同规则重映射主键列位置；仍有主键时使用既有类型化行键并预检剩余键重复，全部成员删除时才回退伪行键。二级索引、目录和行在同一 redb 事务提交，v65/v66 reader gate 不变。

`alter_column_reshape` 覆盖剩余主键重启唯一性、剩余键重复的原子失败及目录 alias；最终 `96ed07b1…` 的 `secondary_index_alter.sql` 原文件 58/0 通过。该扩展不改变单操作 DROP COLUMN 边界，完整 ALTER 和迁移回退仍未验收。[逐行证据](../mo-regression.md#2026-11-14-dropadd-primary-原子主键替换)。
