# ADR 0194：统一向量化执行器阶段 A 第 2 刀（全量聚合、去重、窗口函数与单表收拢）

状态：已实施。向量化执行器 `execute/` 补齐全量聚合函数、`DISTINCT`、复杂 `HAVING` 表达式、`WindowOp` 窗口算子与无 `FROM`/`SLEEP`/`ORDER BY`/`LIMIT`/`OFFSET` 单表路径，并将单表非视图 `SELECT` 统一收拢到 `execute/`。

## 对外契约

MatrixOne 可见的 SQL 行为、NULL/空集语义、溢出、错误码、SQLSTATE、列名标签与 MySQL wire 元数据保持 100% 一致。

## 核心决策

1. **扩展 `HashAggregateOp` 与 `AggregateSpec` 复用现有状态机**：
   - 在 `execute/physical.rs` 中扩展 `AggregateSpec` 与 `AggState`，直接复用 `aggregate/{median,bitwise,statistics}.rs` 实现 `MEDIAN`、`BIT_AND`/`BIT_OR`/`BIT_XOR`、`STDDEV`/`STDDEV_POP`/`STDDEV_SAMP`/`VAR_POP`/`VAR_SAMP`/`VARIANCE`、`ANY_VALUE`、`GROUP_CONCAT`（含多参数、`SEPARATOR`、65535 字节限制）以及各类 `DISTINCT` 聚合，保持 4 MiB 去重/状态预算与外排 spill 语义不变。
   - 扩展 `KeyAtom` / `KeyRef` 支持 `Binary`、`DateTime`、`Timestamp`、`Time`、`Float`、`Decimal` 等全部非 JSON/向量标量键；解除 `compile.rs` 中 `requires_group_plan` 与 `contains_sleep` 的回退限制，同时在 `fold_constant_ast` / `fold_constant_expr` 中跳过 `SLEEP` 以保持运行时求值语义。
   - `parse_aggregate` 与 `rewrite_post_agg_expr` 传播精确的 MO 绑定错误码，支持任意聚合嵌套表达式与复杂 `HAVING` 谓词，以及 `SELECT DISTINCT` 与 `ORDER BY` 列表一致性检查。
2. **在 `PhysicalOp` 中新增 `WindowOp`**：
   - 新增 `PhysicalOp::Window(WindowOp)`，直接复用 `window::plan` 与 `window::Plan::execute` 完成分区、排序、默认框架与 4 MiB 内存预算校验，覆盖 `ROW_NUMBER`、`COUNT`、`SUM`、`MIN`、`MAX`、`FIRST_VALUE`。
   - `build_output_pipeline` 按 `Scan -> Filter -> [HashAggregate -> HavingFilter] -> Window -> Project -> [Distinct] -> [Sort] -> [Limit]` 组装物理计划，同时支持普通单表窗口与聚合后窗口。
3. **保留并行双扫与第 3 刀共用辅助**：
   - `execute/route.rs` 中的 `DecimalSum` 并行双扫特化路径（`select_candidate` + `dual_scan::Scan`）暂留，因为通用 `HashAggregateOp` 当前为单线程扫描而 `dual_scan` 承担冷块并行双扫与 morsel 并发验证。
   - `query::select` / `query::select_ordered` / `aggregate::plan` 仍被视图查询、历史快照、`prepare` 元数据与测试 `Mode::Legacy` 对照调用，待第 3 刀完成多表/视图/派生表/集合运算收拢后整块移除。

## 后续演进

阶段 A 第 3–4 刀将把多表 JOIN（含外连接与半/反连接全形态）、派生表、视图展开、集合运算（`UNION`/`INTERSECT`/`EXCEPT`）与相关子查询全量收拢到 `execute/`，随后整块删除老执行器（`query.rs` / `aggregate.rs` / `join.rs` / `derived_query.rs` / `view_query.rs`）。
