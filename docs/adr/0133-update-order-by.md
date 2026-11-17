# ADR 0133：UPDATE 写前源行排序与限额

- 日期：2026-11-17
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 的 2026-11-17 记录）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/dialect/mysql/mysql_sql.y::update_no_with_stmt` 在普通 UPDATE 的 `table_reference` 产生式中接收 `order_by_opt limit_opt`，PG 风格 UPDATE FROM 使用独立产生式且不接收这两个子句。`pkg/sql/plan/build_update.go::buildTableUpdate` 与 `bind_update.go::bindUpdate` 将 `stmt.OrderBy`、`stmt.Limit` 放入包含旧行和更新表达式的内部 SELECT，源行先排序、截断，再进入写入。

Rust 已支持单表 UPDATE LIMIT 和多目标 UPDATE 的共享 SELECT/JOIN 投影，但 sqlparser 0.53 的 `Statement::Update` 没有 ORDER BY/LIMIT 字段；原 MO dialect 只保存 LIMIT，ORDER BY 在解析期失败。直接在存储扫描顺序上逐行更新无法表达 MO 的写前排序语义。

## 决策

`sql.rs` 的 MO dialect 沿用 LIMIT 的内部标记入口，在分类前保存真实 ORDER BY 表达式、可选 ASC/DESC 和 LIMIT；分类后立即还原为标准 `OrderByExpr`，并把它们与 UPDATE 命令一起传递。方括号内部别名不能由 MySQL 词法输入生成，标记不会成为用户 SQL 或持久元数据。

`projected_update` 统一识别已有多目标 UPDATE 和新增的有序单表 UPDATE。`engine/multi_update.rs` 将排序和限额附着到包含目标旧列、真实行键及赋值表达式的共享查询，`join::update` 复用 SELECT 的表达式绑定、三值比较、稳定排序及 TOP-N 逻辑，随后 `write.rs` 才计算替换行、检查主键和唯一索引并在同一 redb 事务中应用。无 ORDER BY 的单表 UPDATE 继续使用原直接扫描路径。

SQL/二进制 PREPARE 只校验 LIMIT 表达式并验证投影 schema，不在参数绑定前求值；EXECUTE 用实际参数对源行集求值、排序和截断。LIMIT 不改变投影 schema，因此准备阶段可以安全省略其结果截断。普通 JOIN 源行可以参与排序；PG 风格 UPDATE FROM 后的 ORDER BY/LIMIT 继续在解析期拒绝，JOIN/多目标 UPDATE LIMIT 的既有拒绝保持不变。

## 与 MO 的具体差别和边界

MO 使用计划树、绑定上下文和向量 SELECT/TOP-N 节点。Rust 复用行式 JOIN 查询和物化 UPDATE 投影，没有移植计划树、向量执行器或新增排序框架。ORDER BY 读取更新前源行；所有匹配行先完成整句校验，不因逐行写入覆盖后续排序键。匹配但值不变的行仍计入 affected rows，主键替换、DEFAULT、ON UPDATE、索引和事务回滚沿用原 owner。

本块接受普通单表 UPDATE ORDER BY、可选 LIMIT、多排序键及方向、参数化 PREPARE，以及普通 JOIN 源行排序。`NULLS FIRST/LAST`、`WITH FILL`、PG 风格 FROM 后 ORDER BY/LIMIT、JOIN/多目标 LIMIT、临时关系写入和通用大规模流式 UPDATE 不在本块。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB，无 spill。

无新增依赖、存储字段、存储格式、ABI 或 wire 变化；最大格式 v68，ABI 14，feature bits 31。自增列更新、SELECT FOR UPDATE、完整事务隔离、分布式锁和真实断电/满盘恢复不属于本块。
