# ADR 0144：会话临时表二级索引 DDL 的共同路由

- 日期：2026-11-19
- 状态：Confirmed（有界共同机制；最终验收范围见 `docs/mo-regression.md` 的 2026-11-19 记录及机器审计）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_alter_table.go::allowTempTableAlterForIndex` 将会话临时表 ALTER 限定为索引 ADD/DROP；`ResolveAlterTableAlgorithm` 将独立 DROP INDEX/KEY 归为 INPLACE。`pkg/sql/plan/build_ddl.go` 的普通、UNIQUE、FULLTEXT 建索引及删索引继续使用相应索引目录和执行路径。

Rust 的持久表和会话临时表已经共用 Schema、二级索引 backfill/cleanup、FULLTEXT 目录及 `write::execute`。临时表目标分类也已识别 `CreateIndex`、`DropIndex` 和 `Alter`，但 temporary owner 的统一 DDL 拒绝在建索引和删索引之前返回，导致这些既有共同实现无法用于临时表。

## 决策

`engine/temporary.rs::target` 在解析临时表遮蔽关系后，仅将以下命令路由到 `Temporary::write`：

- 独立 `CREATE [UNIQUE|FULLTEXT] INDEX` 和 `DROP INDEX`；
- 已由 `sql.rs` 归类为 `Command::CreateIndex` 的单操作 `ALTER TABLE ... ADD [UNIQUE|FULLTEXT] INDEX`；
- 非空且全部操作为 `AlterOperation::DropIndex` 的 `ALTER TABLE ... DROP INDEX/KEY`。

`Temporary::write` 继续调用同一个 `write::execute`。普通及复合索引复用既有 backfill，唯一索引复用重复值检查和后续写维护，FULLTEXT 复用目录定义及 MATCH 查询，删索引复用条目清理。目录与索引项在同一个会话私有 redb 写事务中提交，显式事务继续使用现有 savepoint；权限检查、SQL PREPARE 和同名持久表隔离保持原 owner。

其他临时表 ALTER 形状维持现有拒绝。持久表路径不变，多操作 ADD INDEX、IVF/向量索引、外键、分区、ALTER INDEX visibility/reindex 和优化器索引选择不在本块范围。

没有新增依赖、存储字段、持久存储格式、ABI、wire 或 spill；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB ALTER/索引 backfill 预算、16 MiB 写集和会话临时表资源边界不变。真实断电、满盘及跨进程恢复不由本块声明验证。

## 最终验收

最终命令、同一冻结二进制哈希、官方逐语句差分和集中测试结果记录于 [MO 回归记录](../mo-regression.md) 与[机器审计](../../compatibility/results/2026-11-19-temporary-secondary-index-ddl-final-audit-macos-arm64.json)。目标官方文件保留的 IVF 相关失败不计为通过，官方忽略、异常和未执行分别报告，不跨文件加总。
