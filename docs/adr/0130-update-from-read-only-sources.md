# ADR 0130：UPDATE FROM 的只读来源与结合性保持

- 日期：2026-11-17
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 的 2026-11-17 记录）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/tree/update.go` 将 PostgreSQL 风格 FROM 独立于目标表保存。`pkg/sql/plan/build_update.go::selectUpdateTables` 把目标及 FROM 只读来源合并到同一个内部 SELECT，`build_constraint_util.go::getUpdateTableInfo` 只从目标树确定可写列，并为 FROM 启用重复命中去重。

既有 Rust parser 明确拒绝 UPDATE FROM。第 60 块的共享 UPDATE 投影已经能表达多来源原始行、隐藏 redb 行键及原子写入，但缺少 FROM 语法、来源树组合和目标限定规则。

## 决策

`sql.rs` 在现有 sqlparser 0.53 UPDATE 入口读取 FROM。逗号优先级低于其右侧显式 JOIN，右侧 JOIN 树作为 NestedJoin 保留；内部 UPDATE 查询使用 `target CROSS JOIN (complete FROM tree)`，避免把 `target CROSS (b LEFT JOIN c)` 改写成 `(target CROSS b) LEFT JOIN c`。PostgreSQL 风格 FROM 后的 ORDER BY/LIMIT 留在语法错误路径，不借用经典单表 UPDATE 的 LIMIT 标记。

`engine/multi_update.rs` 将目标树和 FROM 树分别展开。SET 左列只在目标树中解析，FROM 同名列不会造成未限定左列歧义，也不能成为写入目标；表达式和 WHERE 仍由 `join.rs` 在全部来源上绑定。自连接允许同一物理表分别作为实际目标和只读来源，既有“同一表多个可写 alias”拒绝保持不变。

每个实际目标继续使用 UPDATE 权限，FROM 持久及派生来源使用 SELECT 权限和原有递归鉴权。内部 UPDATE 的视图来源通过 owned 查询输入调用既有 `derived_query → view_query`，保留 DEFINER/INVOKER 链；普通 SELECT JOIN 视图的既有拒绝保持不变，没有把该子范围扩张为通用视图 JOIN。

## 写入与 MO 的具体差别

MO 使用计划树、向量 batch 和聚合 `any_value` 去除重复目标命中。Rust 复用第 60 块的内部 SELECT/JOIN 投影、真实 redb 行键和写层首次命中去重，表达式读取同一 JOIN 行的原始值；目标行只写一次，主键、唯一索引、DEFAULT、ON UPDATE、类型检查及事务回滚继续由原 owner 处理。

本块没有移植 MO 计划树、向量执行器或聚合去重节点，没有新增依赖、存储格式、ABI、wire 或 spill。内部 SELECT/JOIN 保持 4 MiB 物化预算，多目标写集保持 16 MiB 序列化预算。

CTE/WITH UPDATE、生成列、外键、临时关系、视图写入和通用大规模 UPDATE 是独立能力，不因 FROM 来源接入而声明支持。真实断电、满盘、完整预编译 wire、完整事务锁和分布式能力不在本块验收范围。
