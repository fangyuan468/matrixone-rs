# ADR 0136：ALTER TABLE DROP INDEX/KEY 的持久索引生命周期

- 日期：2026-11-18
- 状态：Confirmed（有界持久表共同机制；同一最终候选的集中验收见 `docs/mo-regression.md` 的 2026-11-18 记录及机器审计）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y::alter_table_drop` 将 `DROP INDEX` 与 `DROP KEY` 都绑定为索引删除。`pkg/sql/plan/build_ddl.go::buildAlterTableInplace` 在真实 `TableDef.Indexes` 中解析名称，缺失时返回 1091；`pkg/sql/plan/build_alter_table.go::ResolveAlterTableAlgorithm` 将独立删索引归为 INPLACE。`pkg/sql/compile/ddl.go` 删除对应索引存储和目录项，并保留其他索引。

Rust 已有独立 `DROP INDEX ... ON ...`、Schema 目录、二级索引项清理、FULLTEXT 目录项和有序多操作 ALTER，但锁定的 sqlparser 0.53 没有 `ALTER TABLE DROP INDEX` AST 节点，现有 `AlterOperation` 也无法表达该操作。

## 决策

`sql.rs` 的 MO dialect 只拦截包含 `DROP INDEX/KEY` 的 `ALTER TABLE`，其余 ALTER 仍走原 sqlparser 入口。自定义操作解析复用独立 DROP INDEX 的标识符门禁，将名称暂存在 MySQL lexer 无法产生的方括号内部标记中；规范化 SQL 将其还原为真实 `DROP INDEX` 并做 AST 往返校验。`DROP KEY` 与 `DROP INDEX` 进入同一个 `AlterOperation::DropIndex`，不新增文本特判或第二套索引 owner。

`write.rs::alter` 按操作顺序从最终 Schema 删除命名二级索引，缺失索引和 `PRIMARY` 伪索引名返回 1091。纯删索引及其与 RENAME 的组合不扫描行，提交前用既有 `indexes::cleanup_index` 删除对应条目；FULLTEXT 没有普通二级索引条目，因此只删除目录定义。若同一语句还删除列或更改主键，则沿用既有 `indexes::prepare_reshape/apply`，由最终 Schema 一次性校验并重建全部剩余索引，避免重复清理。目录、行和索引仍在同一个 redb 写事务中提交，后半段缺失索引不会保留前半段内存计划。

权限继续使用 ALTER TABLE 的数据库级 owner，SQL PREPARE 复用通用编译与执行路径。独立 `DROP INDEX ... ON ...` 的 `IF EXISTS`、表级 INDEX 权限和缺失诊断保持原行为。

## 边界

本块接受持久表的普通、唯一、复合及 FULLTEXT 索引删除，以及其与现有 ADD/DROP/RENAME COLUMN、ADD/DROP PRIMARY KEY 的有序组合。临时表不在本块验收范围，其后续共同路由见 [ADR 0144](0144-temporary-secondary-index-ddl.md)；多操作 ADD INDEX、ALTER INDEX visibility/reindex、外键依赖、向量索引、分区和在线大表 ALTER 不在本块范围。Rust 二级索引条目用于唯一性和生命周期维护，本块不新增优化器索引选择。

没有新增依赖、存储字段、存储格式、ABI、wire 或 spill；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB ALTER/索引 reshape 预算和 16 MiB 写集边界不变。真实断电、满盘及跨进程恢复不由本块声明验证。

## 最终验收

同一冻结二进制 SHA256 `cdf23bbe0581a89d5d0e5c7fd871344b714c393911f1da4f16047cb5978c37d2` 串行回放三份未改官方原文件。`dml/show/IndexMetadata.test` 为 **85 成功/0 失败/0 官方忽略/0 异常/0 未执行**，`ddl/index_metadata.sql` 为 **89/0/0/0/0**，两份严格完整通过；后者 success/error 与第 54 块严格基线逐字一致。SI `pessimistic_transaction/select_for_update.sql` 为 **502/103/38/0/0**，相对第 66 块只新增 6 条 DROP INDEX 和 5 条后续 SHOW CREATE 成功，旧成功丢失、新增失败及共同错误块变化均为 0。

最终 14 个 Rust 目标 **64 通过/0 失败/1 个既有 v58 reader 条件忽略**，release build、扩大全目标 Clippy（663.87 秒，仅四项既有允许）、格式、18 项脚本单测、inventory 和 diff check 通过。三份文件共 **27** 个证据产物纳入[机器审计](../../compatibility/results/2026-11-18-alter-drop-index-final-audit-macos-arm64.json)。SI 主文件仍有 103 条独立失败及 38 条官方忽略，`selected_official_files_accepted=false`；临时表、多操作 ADD INDEX、外键、向量、分区和完整 ALTER 未接受。聚合 make check、1009、workspace 全量测试、全量 Go race/vet 和 make experiments 未运行。逐文件分类见 [MO 回归记录](../mo-regression.md#2026-11-18-alter-table-drop-indexkey-持久索引生命周期)。
