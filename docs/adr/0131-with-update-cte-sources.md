# ADR 0131：WITH UPDATE 的非递归 CTE 只读来源

- 日期：2026-11-17
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 的 2026-11-17 记录）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/tree/update.go::Update` 保存 `With`，`pkg/sql/plan/build_update.go::selectUpdateTables` 把它传给内部 SELECT。`pkg/sql/plan/query_builder.go::preprocessCte/bindNoRecursiveCte/buildTable` 统一绑定 CTE 声明和引用，因此 CTE 可以出现在 UPDATE 的目标树或 PostgreSQL 风格 FROM 中，同时只有真实目标列可以写入。

sqlparser 0.53 已把 `WITH ... UPDATE` 表示为 `Query/SetExpr::Update`，但其 MySQL 分支不会读取 UPDATE FROM，既有 Rust 分类又只接受 Query 中的 SELECT。两条入口共同阻断了 WITH UPDATE；已有派生表、内部 UPDATE 投影、逐来源鉴权和写层可以复用，无需新增执行器。

## 决策

`sql.rs` 在 MO dialect 中识别 WITH 后的 UPDATE，复用同一 UPDATE/FROM/LIMIT 解析入口，并保留 `With/Cte` AST。编译边界只接受非递归 SELECT CTE，按声明顺序展开前面的 CTE 引用，再把外层 UPDATE 中的 CTE 关系降为现有 `TableFactor::Derived`。CTE 声明列别名随派生来源传播，引用处 alias 覆盖关系名；显式引用列别名覆盖声明列别名。

降级前逐个校验所有 CTE 声明的支持形状，避免未使用声明中的语法或子句被静默丢弃。新鲜展开的 CTE 查询不在外层更宽的作用域中重复展开，防止后续同名 CTE 改变其既有绑定。递归 CTE、重复名称、CTE 选项及不支持的嵌套 WITH 继续明确拒绝。

执行继续复用 `engine/multi_update.rs`、`join.rs` 和派生查询 owner。目标树中的 CTE 与 FROM 中的 CTE 都是只读来源；SET 左列仍只解析真实目标，持久底层表使用 SELECT 权限，实际目标使用 UPDATE 权限。SQL PREPARE 在降级后的完整 AST 上绑定参数，不新增预编译或 wire 路径。

## 与 MO 的具体差别和边界

MO 使用计划树、CTE binding context 和向量 batch；Rust 将非递归 CTE 内联为行式派生来源，沿用 4 MiB 内部 SELECT/JOIN 物化预算和多目标 16 MiB 写集预算，不移植计划树、向量执行器或 spill。无新增依赖、存储格式、ABI 或 wire 变化，最大格式保持 v68，ABI 14，feature bits 31。

本块接受 UPDATE 目标树和 FROM 中的非递归 CTE 只读来源，不扩展完整 WITH SELECT、递归 CTE、INSERT/DELETE CTE、CTE 写入、物化 hint 或完整子查询。普通单表 UPDATE 的标量子查询既有拒绝保持。生成列、外键、FROM 后 ORDER BY/LIMIT 执行、临时关系或视图目标、完整事务锁及分布式能力不在本块范围。

## 2026-11-26：未引用声明的绑定和授权

原决策只对未使用声明校验形状，导致可跳过目录和权限检查。现按固定 MO `preprocessCte` 的逐声明 check-only 绑定，保留按顺序展开的声明 AST；SELECT、UPDATE 和 CREATE VIEW 以所在执行的同一事务 View 走现有派生查询绑定和来源鉴权，PREPARE 与执行分别检查。视图使用持久来源和原 DEFINER/INVOKER 身份，读取时依据保存的原始 DDL 重新检查。无原始 DDL 的旧视图不能恢复此前已丢弃的声明。递归、嵌套 WITH 等不支持形状仍拒绝。

降级会消除、复制或重排某些占位符；对检测到此类变化的查询返回不支持，而不是执行错误参数。单次引用且顺序保持的已有参数路径继续使用原编译绑定。此检查不是完整的 CTE 参数身份绑定，其他已有参数限制及视图绑定限制仍在。
