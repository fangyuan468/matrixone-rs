# ADR 0024：标量与行值 IN 列表子集

日期：2026-11-11。状态：已实施有限 `IN/NOT IN` 列表，完整类型转换和子查询未完成。

## 依据与取舍

固定 MO 的 [`base_binder.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L1893) 分别处理行值与标量列表，并根据类型把部分列表值转换为比较表达式；其 [`row_constructor.sql`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/operator/row_constructor.sql#L28) 和 [`in_domain.test`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/test/distributed/cases/optimizer/in_domain.test#L70) 是对外行为基准。参考 [PostgreSQL 的标量及行比较语义](https://www.postgresql.org/docs/18/functions-comparisons.html)和 [SQLite 的 IN 真值表](https://www.sqlite.org/lang_expr.html#the_in_and_not_in_operators)：存在相等项时为真；否则若有无法确定的比较则为 NULL；`NOT IN` 只反转确定结果。行值中某字段不相等可使该行比较为假，即使另一字段为 NULL。

隔离实验验证 MO 4.2.8、SQLite 与 mors 在所测数值/字符串同类型、NULL 及行值上结果一致；MO 与 SQLite 在混合数字/字符串转换和 FLOAT 列字面量舍入上有差异，不能直接用 SQLite 的转换规则替代 MO。参考镜像与固定源码是否同版 **Unverified**。逐条观察和摘要见[实验记录](../../experiments/results/2026-11-11-in-list-macos-arm64.json)。

本实现复用已锁定的 `sqlparser` 的 `InList`/`Tuple` 语法树、现有 `Cell` 和表达式比较，包括现有 FLOAT 字面量比较规则；不引入完整 SQLite 或 DataFusion 引擎来实现单个表达式。DataFusion 对连接、聚合、窗口等候选算子的适配仍须另行实验，不能据此断言不需要成熟查询引擎。绑定阶段遍历完整列表，检查行长度和受支持类型；查询和写入在扫描前完成校验，避免空表或短路跳过错误。参数使用现有预处理绑定，SELECT/WHERE、UPDATE/DELETE 条件共用表达式求值。未新增依赖、ABI、能力位或持久格式。

这不是完整 IN：数字/字符串混合转换当前明确拒绝，错误码也不同；日期、decimal、collation、空列表、子查询和其他复杂表达式未对齐；列表按行线性比较，尚无哈希、索引下推或列式执行，资源和大列表性能未验证。使用既有比较器的类型和精度限制也仍适用。

## 验证与复现

主要验收为未改的固定 MO 原始 case/result 和官方测试器，见 [IN 列表阶段复测](../mo-regression.md#in-列表阶段复测)；行值原始文件仍整体失败。补充 JDBC 实验使用全新无挂载的 MO 参考容器和临时 mors，另用内存 SQLite 交叉观察：

```sh
python3 scripts/in_list_probe.py --mo-source /path/to/pinned/matrixone \
  --reference-image matrixorigin/matrixone:4.2.8 --output /tmp/in-list-probe.json
```

该脚本需要事先构建 `bin/mors`、准备固定测试器 JDBC 驱动和本机镜像；容器随机端口并在结束后清理。额外 Rust 测试覆盖空表校验、预处理、写入与 FLOAT，不能替代上游原始用例。
