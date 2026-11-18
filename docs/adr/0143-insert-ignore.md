# ADR 0143：INSERT IGNORE 的共同冲突忽略与除零规则

- 日期：2026-11-18
- 状态：Implemented（有界共同机制；集中验收结果见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y` 将 INSERT 后的 IGNORE 表示为冲突忽略；`pkg/sql/plan/build_constraint_util.go` 通过 `onDuplicateIsIgnore` 传递该标记，`pkg/sql/colexec/onduplicatekey/on_duplicate_key.go` 在 `IsIgnore` 时跳过冲突行。`pkg/sql/plan/function/baseTemplate.go::checkDivisionByZeroBehavior` 与 `pkg/frontend/mysql_cmd_executor.go::isIgnoreStatement` 使 INSERT IGNORE 即使处于严格模式也把除零结果写成 NULL。

Rust 原先虽能解析部分标准 INSERT AST，但 canonical SQL 丢掉 IGNORE，随后统一以语句含未支持子句拒绝；INSERT SET 的方言入口也没有保存该标记。普通 INSERT、UPDATE、DELETE 共用严格 DML 除零开关，无法表达 IGNORE 的独立规则。

## 决策

MO dialect 的 INSERT SET 与标准 VALUES/SELECT 入口都保留 `Insert.ignore`，分类和 canonical SQL 往返不再丢弃它。普通执行和 SQL PREPARE 因而使用同一编译结果。IGNORE 与冲突更新子句的组合继续明确拒绝。

写层复用 ODKU 的 `DuplicateState`，在每一候选行写入前检查持久行及本语句暂存行的主键和唯一索引冲突。IGNORE 命中任一冲突时跳过该候选并继续后续行，返回的新增行数不包含被跳过行；没有冲突的候选仍由同一状态机登记行键和唯一键。无唯一约束表保持逐行插入，唯一键中的 NULL 继续遵守现有索引规则。普通 INSERT 的 1062 与 ODKU 更新路径不改变。

`Sequences::fill` 仍在冲突过滤前统一分配序号，因此被忽略候选也消耗自增值。持久及临时 sidecar、自治高水位、业务 ROLLBACK 空洞、LAST_INSERT_ID 和重开复用原实现，没有第二套序号 owner。

执行 INSERT IGNORE 及其来源查询时关闭严格 DML 除零错误，`/`、`DIV`、`%` 的零除结果写成 NULL；普通 INSERT、UPDATE、DELETE 和普通 SELECT 保持第 73 块规则。列数、目标表、NOT NULL、类型转换及其他非重复冲突错误继续返回，失败语句保持行和索引原子性。

## 边界

本块只接受上述主键/唯一键冲突忽略、序号消耗和 INSERT 除零规则及其在 VALUES、SET、SELECT、持久/临时表、SQL PREPARE、ROLLBACK 和重开中的组合。IGNORE 不是通用错误抑制：NOT NULL、列数及其他转换错误不静默降级；外键、分区、越界裁剪和 IGNORE 与 ODKU 组合不在范围内。本块也不扩展 ODKU 更新主键、唯一键或自增列的既有限制。

没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读/重塑预算和 16 MiB 写集边界不变。真实断电、满盘及跨进程恢复不由本块声明验证。

## 聚焦验证

新增 `insert_ignore.rs` 四个集中测试，覆盖已有及批内主键/唯一键冲突、INSERT SET、无唯一约束表、多个唯一键 NULL、持久索引重开、被忽略行的自增消耗、自治高水位、临时表、业务 ROLLBACK、参数化 SQL PREPARE、VALUES/SET/SELECT 除零，以及 NOT NULL、列数和语句原子性。最终 Rust、构建、静态检查及官方逐文件结果见 `docs/mo-regression.md` 与本块机器审计。
