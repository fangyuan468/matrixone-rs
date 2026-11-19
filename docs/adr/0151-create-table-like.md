# ADR 0151：事务性 CREATE TABLE LIKE 的 Schema 克隆

- 日期：2026-11-19
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y:9054-9062` 将 `CREATE [TEMPORARY] TABLE [IF NOT EXISTS] target LIKE source` 表示为独立的 `IsAsLike` 形状。`pkg/sql/plan/build_ddl.go:732-787` 使用当前 snapshot 解析源表，非 BASE TABLE 返回内部错误；`pkg/sql/plan/build_show_util.go::ConstructCreateTableSQL` 从源 TableDef 重建列、主键、索引及其他已保存定义，再以目标名称重新进入 `buildCreateTable`。`pkg/frontend/authenticate.go:6139-6142` 对该 AST 要求目标数据库 CREATE TABLE 权限，只有 CTAS 在 `authenticateCreateTableAsSelectSourcePrivilege` 中追加来源 SELECT 检查。

Rust 已有 `Command::Create` 的推断 Schema 通道、事务 `View`、持久及临时表 owner、统一对象 ID/序号分配和二级索引/FULLTEXT 目录，但 LIKE 在分类时被统一拒绝。直接复制源目录 JSON 会共享 relation、主键、索引和序号身份，并把源行高水位误当作目标初始状态；另建 DDL 写路径则会绕过目标权限、IF NOT EXISTS、事务回滚及格式门槛。

## 决策

分类层只接受独立 LIKE 形状，保留 TEMPORARY、IF NOT EXISTS、目标和源名称。LIKE 与显式列、约束或 AS query 混用明确报错；canonical SQL 输出 LIKE，不生成空列清单，SQL PREPARE 每次 EXECUTE 重新编译并读取当时 Schema。

`engine/insert_select::materialize` 在 CTAS query 处理前识别 LIKE，经当前授权语句的同一事务 `View` 解析源。该入口覆盖显式事务中的读己之写、跨库、持久表 LIKE 会话临时源及临时目标。VIEW 和虚拟系统表按非 BASE TABLE 拒绝，缺失源返回 1146。该路径不读取源行，也不为源增加 SELECT 权限；目标仍由原 `write::execute` 检查 CREATE 权限并记录 ownership。

`schema::create_like_schema` 克隆现有 `Schema` 中可表示的列、默认值、自动时间属性、主键及全部持久索引定义，包括普通/UNIQUE/FULLTEXT 算法、parser 和 comment。随后清除 relation/database/primary/sequence/created_time 身份、每个索引 ID 及每列 `sequence_slot`。原 CREATE owner 在同一事务中重新分配全部对象身份、设置创建时间、绑定时间默认并按目标会话选项创建全新序号；目标为空表，从独立计数器开始，源高水位、源行和源后续 DDL/DML 均不属于克隆内容。

没有按索引名称过滤或静默丢弃持久索引。IVFFLAT/HNSW 的建索引与搜索执行不属于本块；当前普通 CREATE 尚不能产生这些索引，后续第 84 块扩展同一索引定义生命周期。外键、分区和表 CLONE 也保持独立边界。

当前 `Schema` 没有表 COMMENT、charset 或 collation 的完整持久字段。本块不声称新增这些存储能力；列 comment、索引 comment 以及已持久化的其他列/索引定义继续保留。现有 4 MiB 内部读预算、16 MiB 写集及会话临时表资源边界不变，无 spill。没有新增依赖、存储字段、存储格式、ABI 或 wire 变化；最大格式 v68，ABI 14，feature bits 31。

## 聚焦验证

`create_table_like.rs` 集中覆盖跨库、字面量及算术默认值、自动时间属性、独立对象身份、普通/UNIQUE/default/ngram FULLTEXT 索引、空目标、序号独立、源/目标 DDL/DML 隔离和重开；另覆盖稳定 sequence slot 重置、SQL PREPARE 后 ALTER 的 EXECUTE 时解析、显式事务回滚/提交、IF NOT EXISTS、临时源/目标、VIEW/system relation、权限及畸形 LIKE 组合。相邻 FULLTEXT、临时表、序号、索引、显式 DDL、SQL PREPARE 和目录测试继续串行运行。

最终 SHA256 `516ec1f345ada92ff04a88f476ac13f1cd051aa48f0272184d0b7369dd571166` 串行回放未修改的 `database/create_table_like.sql` 与 `ddl/create_table_like.sql`，并与同 HEAD 第 81 块冻结基线按官方语句行号比较成功和错误块。两份分别从 17/8 变为 24/1、从 77/61 变为 113/25，新增 7 和 36 条成功，丢失成功及新增错误行均为 0。分区、外键、SHOW CREATE VIEW 及其他独立能力的保留失败不计为本块通过；精确行号、退出状态、哈希和产物路径见 `docs/mo-regression.md` 与 `compatibility/results/2026-11-19-create-table-like-final-audit-macos-arm64.json`。
