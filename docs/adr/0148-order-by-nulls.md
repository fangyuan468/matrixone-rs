# ADR 0148：ORDER BY NULLS FIRST/LAST 的共同排序机制

- 日期：2026-11-19
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/query_builder.go::bindOrderBy` 将排序方向与 `tree.NullsFirst/NullsLast` 分别写入 `OrderBySpec`。`pkg/sql/colexec/order/order.go` 和 `pkg/sql/colexec/top/top.go` 在构造比较器时默认 `nullsLast = DESC`，显式 `NULLS FIRST/LAST` 则覆盖默认值。因此未指定空位时 ASC 为 NULLS FIRST、DESC 为 NULLS LAST；显式空位与非空值的升降序是两个独立维度，全排序和有界 TOP-N 使用相同规则。

Rust 的 `expr::compare` 将 NULL 视为最小值。既有 `RankedRow` 对整个比较结果应用 DESC 反转，默认空位已经符合上述规则，但 `query.rs::select_rows_with` 对任何显式 `nulls_first` 统一返回 `ORDER BY modifier is not implemented`。有序 UPDATE 的 MO 后置子句适配也只保留 ASC/DESC，无法把显式空位传入同一查询执行路径。

## 决策

`query.rs` 以 `SortKey` 同时保存表达式和 `SortDirection { ascending, nulls_first }`。缺省空位由有效排序方向推导，显式空位独立保留。`RankedRow::compare_keys` 对每个键先处理 NULL/非 NULL 的位置，再仅对两个非 NULL 值复用 `expr::compare` 并应用 ASC/DESC；相等键继续比较后续键，既有稳定全排序、TOP-N 堆和重复键顺序保持不变。

所有主要查询继续复用 `select_rows_with`：派生表、UNION、JOIN、聚合、CTAS、有序 UPDATE 的源行排序以及 SQL PREPARE 不增加执行分支。单列 PRIMARY KEY 有序扫描仍只依据方向选择正向或反向扫描；该键非空，显式空位不改变扫描结果。FULLTEXT 隐式 DESC 排序使用同一缺省空位规则。`WITH FILL` 继续明确拒绝。

sqlparser 0.53 没有 UPDATE ORDER BY/LIMIT 的语句字段，既有 MO 后置子句适配使用内部 bracket alias marker 暂存排序表达式及方向。本块为 marker 增加 `_nulls_first`/`_nulls_last` 后缀，并在分类恢复真实 `OrderByExpr` 时还原 `nulls_first`。canonical SQL 与 PREPARE 往返因此保留显式空位；其他后置子句和错误守护不变。

MO 使用计划 `OrderBySpec`、向量 ORDER/TOP 及比较器。Rust 复用行式键求值、比较和 redb 扫描，没有移植物理计划或新增排序执行器。

本块接受全排序、LIMIT/OFFSET 有界 TOP-N、主键有序扫描守护、派生表、UNION、JOIN、聚合、CTAS、单表/JOIN 有序 UPDATE 和 SQL PREPARE 中的显式 NULLS FIRST/LAST，以及默认空位回归。`WITH FILL`、窗口排序、`ORDER BY TRUE` 诊断、独立括号 UNION 形状和 SELECT PREPARE 的参数化 LIMIT 不在本块范围。

没有新增依赖、存储字段、存储格式、ABI、wire、spill 或预算变化；最大格式 v68，ABI 14，feature bits 31。现有 4 MiB 内部读预算和 16 MiB 写集边界不变。真实断电、满盘、跨进程恢复及多写者语义不由本块声明验证。
