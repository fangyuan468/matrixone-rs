# ADR 0132：算术常量表达式列默认值

- 日期：2026-11-17
- 状态：Confirmed（有界单机共同机制；集中验收见 `docs/mo-regression.md` 的 2026-11-17 记录）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/build_util.go::buildDefaultExpr` 使用 DefaultBinder 绑定无列默认值表达式，经 `makePlan2CastExpr` 转换到目标类型，再由 `ConstantFold` 在 DDL 时求值；原始表达式与求值结果分别进入目录元数据。`build_ddl.go::buildTableDefs` 和 `build_alter_add_column.go` 共用该入口，INSERT、UPDATE 与多目标 UPDATE 的 `DEFAULT` 读取同一列定义。

Rust 的 ADR 0086 已持久化 `ColumnDefault { value, sql, display, timestamp_scale }`，但 `schema.rs::literal_default_shape` 只接受字面量和 CURRENT_TIMESTAMP，导致 `DEFAULT 251 + 38`、`DEFAULT (1+12)` 等确定性算术表达式在 DDL 边界统一拒绝。

## 决策

`schema.rs` 识别由既有字面量、括号、一元 `+/-` 和二元 `+ - * / DIV MOD %` 组成的确定性常量表达式。新增 `default_expr.rs` 在 DDL 绑定阶段复用 `expr::eval`、`bind` 的类型规则和 `schema::coerce`，将结果写回既有 `ColumnDefault`。`sql.rs` 的 CREATE/ALTER 列绑定和 `write.rs` 的实际 CREATE 都调用同一入口；ALTER ADD 的已有行回填、INSERT/UPDATE/ODKU、SQL PREPARE、事务、目录展示和重启继续读取原元数据 owner。

形状检查仍使用清空字符串内容后的 AST，实际求值只使用原始 AST。求值上下文没有表、outer scope、用户变量或子查询执行器；形状边界同时排除列引用、参数、函数和其他表达式。字面量负数继续走 ADR 0086 的原路径，避免改变既有目录文本。`DATE '...'` 这类 sqlparser `TypedString` 常量也经同一类型化求值入口处理。动态时间默认值仍由 ADR 0128 的 CURRENT_TIMESTAMP owner 处理。

## 与 MO 的具体差别和边界

MO 使用计划表达式、DefaultBinder、向量 batch 和通用 ConstantFold。Rust 只对上述确定性 AST 复用行式标量求值器，在 DDL 时保存常量值；没有移植计划树、向量执行器或通用折叠框架，也不引入运行时表达式默认值。除零、溢出、目标类型转换、非空约束和 AUTO_INCREMENT 冲突在 DDL 时失败，失败语句不写入目录。

本块接受确定性算术及 TypedString 常量默认值，不接受列引用、用户/系统变量、参数、任意函数、子查询、生成列或通用表达式默认值。`NOW()` 等动态函数别名不在本块扩展；既有 `schema::coerce` 不支持的转换（包括 FLOAT 表达式直接写入 DECIMAL）继续明确拒绝。持久化结构沿用 v53 起的 `ColumnDefault`，无新增字段、依赖、存储格式、ABI 或 wire 变化，最大格式保持 v68，ABI 14，feature bits 31。既有扫描、写集和取消预算不变。
