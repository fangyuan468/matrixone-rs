# ADR 0193：统一向量化执行器阶段 A 第 1 刀（底座统一与消解寄生依赖）

状态：已实施。向量化执行器 `execute/` 统一承接 OLTP 索引点查、未提交事务自读、临时表/虚拟系统表/订阅表与长尾标量表达式求值，并彻底消除对老执行器 `prepare` 闭包的元数据寄生依赖。

## 对外契约

MatrixOne 可见的 SQL 行为、错误码、SQLSTATE、列名标签与 MySQL wire 列元数据（类型、长度、精度/标度、可空性与浮点显示精度）保持 100% 一致。

## 核心决策

1. **统一 `ScanOp` 数据源**：
   - `View::with_scan_with_io` 接入会话临时表（`View::temporary`）；`ScanOp` 接入虚拟系统表（`virtual_system_rows`）、订阅表（`column_table` 解析）以及未提交事务写视图（`!view.is_committed_read()`，通过 `View::scan_column_rows` 合并冷热已提交行与 `WriteTransaction`/`SqlWrites` 私有增量并按有界 `Budget` 打包为 `DataChunk`）。
   - `ScanOp` 新增 `ScanLookup`（`PrimaryPrefix` 与 `SecondaryIndex`），在 `build_leaf_node` 接入 `expr::primary_key_prefix` 与 `query::secondary_lookup`，移除 `route::single_table_index_lookup` 退回老引擎分支。
2. **引入 `ScalarFallback` 统一标量兜底**：
   - 在 `BoundExpr` 与 `BoundPredicate` 中新增 `ScalarFallback` / `Expr` 变体，在编译期通过 `sqlparser::ast::visit_expressions_mut` 绑定列槽位与标量子查询占位符并调用 `bind::validate_expr_in` 校验类型，在行求值期复用 `crate::expr::eval` 与 `EvalContext`。
   - 热点向量化算术、比较与字符串切片继续走紧凑快路径，长尾 MO 标量函数（字符串、日期、JSON、向量、正则、CAST 等）不再因缺少手写向量化内核而整体退回老执行器。
3. **独立构造 `Reply` 元数据并消除 `prepare` 闭包**：
   - `compile_select` 直接产出 `(PhysicalPlan, Schema, Vec<Column>)`，复用 `labels::expression` 与共享 `query::projection_column` 构造完整的 wire 元数据，彻底删除 `route::select_general` 与 `engine.rs` 中的 `prepare` 闭包参数及 `select_derived`/`select_cte` 冗余包装。
   - `route::select` 中的 Q6 `DecimalSum` 并行双扫保留独立数值累加特化，但元数据独立构造，不再寄生调用 `query::select_ordered(..., true, true, None)`；未提交写、特殊表源或索引点查直接下沉 `select_general`。
   - `engine.rs` 在进入 `select_general` 执行 CTE/派生表前通过 `authorize_query_relations` 完成全量关系权限与系统表可见性校验。

## 整数列 SPACE

投影和谓词直接绑定整数列槽位，在列批选中的行上调用共享的 `string_functions::space`。有符号和无符号列均保留原有空值和上限语义，超过 8000 仍可在执行期报错，因此继续受谓词移动检查约束。其他参数形状仍由标量求值器处理，保留字面量、转换和易变表达式的求值规则。写入和默认值等标量调用复用同一函数。

固定 MO 的 `SpaceNumber` 从数值向量生成字符串，受选行和错误检查约束。DuckDB 的 `repeat` 同样从列批参数生成字符串，但有自己的长度规则。mors 使用已有的列批绑定和共享函数，保留固定 MO 的 `SPACE` 上限和错误语义。[MO 实现](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_unary.go#L4392-L4411) · [MO 原例](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/function/func_string_space.result) · [DuckDB 实现](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/extension/core_functions/scalar/string/repeat.cpp#L34-L61)

## 后续演进

阶段 A 第 2–4 刀将在 `execute/` 补齐通用聚合、窗口函数、外连接与集合运算后，整块删除老逐行执行器（`query.rs` / `aggregate.rs` / `join.rs` / `derived_query.rs` / `view_query.rs`）。
