# ADR 0158：LIKE / ILIKE 的显式 ESCAPE 与规范化字符串边界

- 日期：2026-11-20
- 状态：Confirmed（有界共同机制；最终验证范围见 `docs/mo-regression.md` 和机器审计）

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 在 `pkg/sql/parsers/tree/expr.go:306-383` 的 `ComparisonExpr` 保存 Escape，并在 `pkg/sql/plan/function/func_builtin_regexp.go:618-657` 编译 LIKE 正则。Matrixflow `export_task.go:474-485` 用 `!` 转义用户关键字，`agent_conversation.go:785-797,917-919` 用反斜杠转义 `\`、`%`、`_`，两处都通过绑定参数传入 pattern，并可位于 IN 或 EXISTS 子查询中。

固定 MO 独立参考实例实测接受显式 ESCAPE 语法，但当前匹配器仍只处理默认反斜杠：`ESCAPE '!'` 没有把 `!%`、`!_` 解释为字面通配符，空串和多字符 ESCAPE 也未拒绝。其普通文本协议直接发送 `?` 还会报“only prepare statement can use ? expr”。本块以 Matrixflow 的真实搜索需求为合同，执行显式单字符 ESCAPE；与固定 MO 当前执行的上述差异是有意差异，不声称逐字等同。

## 决策

`like::escape` 是 LIKE 和 ILIKE 共用的校验入口。省略 ESCAPE 时返回默认反斜杠；显式值必须恰好为一个 Unicode 标量，空串及多个标量在绑定期明确报错。普通值、pattern、NULL、NOT LIKE 和既有类型检查保持原 owner，非 ASCII ILIKE 仍按原边界拒绝。

`like::compile` 使用同一个 escape 字符处理 `escape + %`、`escape + _` 和 `escape + escape`，其余 `%`、`_` 保持通配含义，末尾单独 escape 按字面量处理。原有 Unicode 码点匹配、4096 字节模式、16 MiB 匹配工作量、取消检查和正则编译预算不变。每条语句的四条 LRU 正则缓存以 `(escape, pattern)` 为键，避免同一 pattern 在不同 ESCAPE 下复用错误正则；缓存仍不跨语句、会话或租户共享。

sqlparser 0.53 的 AST Display 输出已解码的字符串内容。语句形状复核再次解析 canonical SQL 时，`MoDialect.canonical` 因而关闭 MySQL 输入字符串的反斜杠解码，防止 `ESCAPE '\\'` 的 AST 值被再次解码成未终止字符串。该规则只用于内部 canonical 往返；客户端原始 SQL 的 `\_`/`\%` 保留规则和旧持久视图的 legacy reader 不变。

本块不新增依赖、存储字段、格式、ABI、wire 或 spill。最大存储格式保持 v70，ABI 14、feature bits 31 不变。持久视图中的 LIKE 仍沿用既有拒绝边界，不因表达式执行支持而放行。

## 保留边界

只接受 sqlparser 能表示为字面量 `escape_char` 的 LIKE/ILIKE；ANY、参数化 ESCAPE、完整 collation 和非 ASCII ILIKE 未扩张。固定 MO 忽略显式 ESCAPE 的行为不复制到 Rust。完整 JSON 操作数 LIKE、旧结果标签差异和其他字符串函数不属于本块。

## 验证要求

集中测试覆盖显式 `%/_`、escape 自身、ASCII ILIKE、Unicode、NULL、非法空/多字符、同 pattern 不同 ESCAPE 的缓存隔离，以及 Matrixflow 两处参数化、IN/EXISTS 子查询原形状。既有数值 LIKE 测试中的 `(1.2/2)` 拒绝断言需由第 88 块冻结程序复核；若基线已支持精确 DECIMAL 除法，则只更新过期断言并保留精确 scale 结果检查。

相邻回归覆盖 canonical SQL、持久视图边界、子查询、PREPARE、条件表达式、字符串组合和精确除法。最终运行全目标 Clippy、release build、inventory 和静态检查；以第 88 块冻结程序采集 `function/func_like.test` 基线，再用本块同一冻结候选串行回放并逐语句比较成功 SQL 和完整错误块。官方文件没有显式 ESCAPE 直接案例，不能用其守护结果替代 Matrixflow 原形状验收。
