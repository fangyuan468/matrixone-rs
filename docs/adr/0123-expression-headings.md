# ADR 0123：MO 表达式自动列名

日期：2026-11-15。状态：已实施共同格式化，完整表达式求值与 wire 类型继续受既有边界约束。

## 决定

未别名 SELECT 投影的列名由 `labels::expression` 统一生成。普通标量查询、聚合重写、JOIN 投影和关系绑定共用该入口；显式别名、直接列名、会话变量标签和表达式求值保持原 owner。最外层括号在标题入口剥离，内部显式括号保留。

格式规则包括：标识符不加引号；字符串值不带 SQL 引号并保留 MO 的反斜杠与控制字符表示；NULL、布尔值、逻辑及类型关键字使用小写；`!=`、IN、BETWEEN、LIKE、IS、量化比较、CASE、CAST、函数、EXTRACT、COLLATE、CEIL/FLOOR、十六进制和位字面量递归格式化。保留函数名及标识符原始大小写、DISTINCT/ALL、GROUP_CONCAT 分隔符、SERIAL_EXTRACT 类型和标量子查询的既有格式。

PREPARE 在参数替换为 NULL 做类型推断前，将含 `?` 的未别名投影标题保存到准备 AST 的 alias；普通执行不经过此步骤，执行时仍从原 SQL 绑定实际参数。该改动只影响结果列名和由这些标题派生的 Schema 名称，不改变参数值、表达式求值、结果类型、行值、权限、持久 SQL、ABI、存储格式或 wire 类型。旧对象无需迁移，最大格式保持 v67。

## MO 依据与 Rust 适配

- 固定 MO `pkg/sql/plan/query_builder.go::appendSelectList`：显式别名使用 `Origin()`，直接列使用 `ColNameOrigin()`；其他未别名表达式剥离外层 `ParenExpr` 后调用 `tree.String(expr, dialect.MYSQL)`。
- 固定 MO `pkg/sql/parsers/tree/format.go` 与 `expr.go`：递归输出操作数、关键字、函数参数、CASE、CAST 和括号，`ParamExpr.Format` 输出 `?`；`constant.go` 定义字面量与反斜杠格式。
- Rust 复用锁定的 sqlparser 0.53 AST，不移植 MO 计划树或向量算子。sqlparser 用 `Nested` 保留显式括号，用 `BinaryOperator` 合并算术和比较节点，并把部分函数语法表示为独立 AST 变体；格式化模块处理这些结构差异，不把 AST `Display` 当作 MO 标题契约。
- 子查询标题继续通过只读 token 渲染降低 SQL 关键字大小写并去除字符串引号，避免把字符串内容重新解析为 SQL。当前无法由现有 SQL 编译路径执行的 AST 变体不因此获得执行能力。

## 验证与限制

普通、聚合、派生、JOIN、PREPARE 和既有字符串/向量标签由 Rust 窄测覆盖；未改官方 MO case/result 的回放结果见 `docs/mo-regression.md` 与本块机器审计。本块不接受完整表达式求值、完整子查询、完整结果类型或完整 wire 元数据；这些能力保持各自既有验收状态。
