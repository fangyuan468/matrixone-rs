# ADR 0194：统一向量化执行器阶段 A 第 2 刀（全量聚合、去重、窗口函数与单表收拢）

状态：已实施。向量化执行器 `execute/` 补齐全量聚合函数、`DISTINCT`、复杂 `HAVING` 表达式、`WindowOp` 窗口算子与无 `FROM`/`SLEEP`/`ORDER BY`/`LIMIT`/`OFFSET` 单表路径，并将单表非视图 `SELECT` 统一收拢到 `execute/`；同时完成 `execute/compile/` 目录拆分、`aggregate/core.rs` 抽离、`execute/window.rs` 接入 `Budget` + `spill.rs` 以及 `window.rs` 整文件删除。

## 对外契约

MatrixOne 可见的 SQL 行为、NULL/空集语义、溢出、错误码、SQLSTATE、列名标签与 MySQL wire 元数据保持 100% 一致。

## 核心决策

1. **目录化拆分与聚合计算内核抽离**：
   - 将 `crates/kernel/src/execute/compile.rs` 按职责拆分为 `crates/kernel/src/execute/compile/{mod,aggregate,expr,join,select,subquery,tests}.rs`。
   - 新增 `crates/kernel/src/aggregate/core.rs` 抽离纯聚合累加器操作、DECIMAL 精度规则、标量键与荷载估算等无扫描耦合辅助逻辑，由 `execute/` 与 `aggregate.rs` 直接复用；`execute/physical.rs` 中 `HashAggregateOp` / `AggState` 复用上述逻辑与 `aggregate/{bitwise,median,statistics,external}.rs` 实现全量聚合、`DISTINCT` 聚合与 `GROUP_CONCAT`（保持 4 MiB 去重/状态预算与外排 spill 语义）。
2. **`execute/window.rs` 接入 `Budget` + `spill.rs` 并删除 `window.rs`**：
   - 整文件删除 `crates/kernel/src/window.rs`，在 `crates/kernel/src/execute/window.rs` 实现 `WindowPlan`、`needed`、`contains_in_current_query`、`plan`、`execute` 与 `execute_rows`，统一接入 `batch/lease.rs` 的 `Budget` 与 `execute/spill.rs`（`ExternalSortRuns::merge_with_keys`），移除原 4 MiB 硬上限。
   - `build_output_pipeline` 按 `Scan -> Filter -> [HashAggregate -> HavingFilter] -> Window -> Project -> [Distinct] -> [Sort] -> [Limit]` 组装物理计划，同时支持普通单表窗口与聚合后窗口。
3. **单表去回退与第 3 刀最小留壳**：
   - `execute/route.rs` 对单表查询、单表聚合、`SELECT DISTINCT` 与单表窗口一律走 `execute/`（即使在 `Mode::Legacy` / `MORS_EXEC_ENGINE=legacy` 下也不再回退到已退役的单表老驱动）。
   - `execute/route.rs` 中的 `DecimalSum` 并行双扫特化路径（`select_candidate` + `dual_scan::Scan`）暂留，承担冷块并行双扫与 morsel 并发验证。
   - 将 `has_subquery` 迁至 `bind.rs`、`secondary_lookup` 迁至 `expr.rs`，解除 `write.rs`、`ivfflat.rs`、`engine/select_lock.rs` 对老执行器壳的依赖；`query.rs` 与 `aggregate.rs` 仅保留供第 3 刀（`join.rs`、`derived_query.rs`、`view_query.rs`、`subquery.rs`、`views.rs` 与历史快照）调用的 `pub(crate)` 最小入口并标注 `TODO(cut-3a/3b/3c)`。

4. **窗口 SUM 复用数值累加器**（2027-01-01）
   - 窗口负责分区、顺序、并列行和 NULL 处理。非空实参按绑定后的 SUM 输出类型传给 `aggregate/core.rs::numeric_add`。窄整数已扩宽，DECIMAL 保留标度，精度已扩展至 38 或 65。窗口 BOOL 沿用 BIGINT 输出，普通 SUM 对 BOOL 的绑定限制不变。
   - 固定 MO `f964de9b` 的 `pkg/sql/colexec/window/window.go` 通过 `aggexec.MakeAgg` 构造聚合器。DuckDB `c3bea7d6` 的 `src/function/window/window_aggregate_function.cpp` 从绑定窗口取得聚合函数。这两处用于对照职责划分。错误码和边界条件按 [mors 三入口实测](../compatibility.md#sum-checks-31a41dd6) 登记。

## 后续演进

阶段 A 第 3–4 刀将把多表 JOIN（含外连接与半/反连接全形态）、派生表、视图展开、集合运算（`UNION`/`INTERSECT`/`EXCEPT`）与相关子查询全量收拢到 `execute/`，随后整块删除老执行器（`query.rs` / `aggregate.rs` / `join.rs` / `derived_query.rs` / `view_query.rs`）。
