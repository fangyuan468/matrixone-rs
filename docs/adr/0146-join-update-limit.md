# ADR 0146：JOIN UPDATE 的写前 LIMIT 与多目标去重顺序

- 日期：2026-11-19
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 的 2026-11-19 记录）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y::update_no_with_stmt` 在单个 `table_reference` 产生式中接收 `order_by_opt limit_opt`。该产生式包括 JOIN，并允许 SET 同时写入 JOIN 中的多个目标；顶层逗号分隔的 `table_references` 多表产生式不接收 ORDER BY/LIMIT，PostgreSQL 风格 UPDATE FROM 使用另一产生式，也不接收这两个子句。

`pkg/sql/plan/build_update.go::buildTableUpdate/selectUpdateTables` 把旧行、行身份和更新表达式组成内部 SELECT，并附着 `stmt.OrderBy/stmt.Limit`。`pkg/sql/plan/build_dml_util.go::makePreUpdateDeletePlan` 随后才为 JOIN／多目标写入追加以目标列分组的 `any_value` 去重节点。因此 LIMIT 作用于 JOIN 源行，之后每个实际目标再分别去除重复命中。

Rust 已把 JOIN UPDATE 交给 `engine/multi_update.rs` 的共同投影，`join::update` 已支持源行排序和 TOP-N，`write.rs::execute_multi_update` 已按真实 redb 行键去重。解析层却把所有多来源 UPDATE 的 LIMIT 统一拒绝，无法使用这条现有共同路径。

## 决策

`sql.rs::parse_mo_update` 只记录 UPDATE 目标树是否经过顶层逗号扩展。单个 `table_reference` 继续接收 ORDER BY，并新增接收 LIMIT；顶层逗号多表和 UPDATE FROM 的后置 LIMIT 留在语法错误路径。既有逗号目标 ORDER BY 行为不在本块改变。分类层删除多来源 UPDATE LIMIT 的统一拒绝，不再按语句或目标表增加特判。

`engine/multi_update.rs::Plan::bind` 继续把 LIMIT 附着到包含全部目标旧列、隐藏行键及赋值表达式的共享查询。`join::update` 先求值、排序和截断源行，写层再逐目标首次命中去重并计算替换行。重复命中占用 LIMIT 的源行名额，同一目标行只写一次；多个实际目标分别计数和去重，affected rows 保持既有逐目标语义。

SQL PREPARE 只绑定 LIMIT 表达式和投影 Schema，EXECUTE 使用实际参数截断物化行。WITH UPDATE 的非递归 CTE、跨表原始行表达式、DEFAULT、ON UPDATE、自增高水位、主键和唯一索引预校验、事务回滚及语句原子性均复用原 owner。

## 与 MO 的具体差别及边界

MO 使用计划树、向量 SELECT/TOP-N 和聚合 `any_value` 节点。Rust 复用行式 JOIN 查询、稳定排序、TOP-N、物化投影和真实 redb 行键，没有引入聚合节点、向量执行器或新的写状态机。

本块接受 JOIN 下一个或多个实际写目标的 ORDER BY/LIMIT、无 ORDER BY 的 LIMIT、重复源行先截断后去重、SQL PREPARE、WITH UPDATE 和事务回滚。顶层逗号多表 LIMIT、UPDATE FROM 后 ORDER BY/LIMIT、`NULLS FIRST/LAST`、`WITH FILL`、临时关系写入和通用大规模流式 UPDATE 不在本块。

内部 SELECT/JOIN 保持 4 MiB 物化预算，多目标写集保持 16 MiB，无 spill。没有新增依赖、存储字段、存储格式、ABI 或 wire 变化；最大格式 v68，ABI 14，feature bits 31。真实断电、满盘、完整事务锁和分布式能力不在本块验收范围。
