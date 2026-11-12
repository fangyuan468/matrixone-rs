# ADR 0100：有界 BETWEEN 表达式

## 决定

在现有表达式绑定和求值路径中支持 `BETWEEN` / `NOT BETWEEN`，用于投影、过滤、连接条件及写入谓词，并复用既有参数、比较、日期时间与小数处理。边界包含端点；比较结果遵循三值逻辑：任一比较为假时结果为假，否则未知值传播；`NOT BETWEEN` 对结果取三值逻辑反。求值时缓存被比较表达式的原始值，每个边界仍按对应的既有比较规则转换。绑定阶段检查两个边界，即使表为空也不静默接受不支持的类型。

视图持久化 SQL 定义；旧读取器不支持新表达式，故创建视图时遍历整个定义并拒绝其中的 `BETWEEN`，在现有视图的外层查询中仍可使用。未更改持久化格式、ABI 或依赖；今后开放视图定义时须解决旧读取器门禁和升级路径。

## 参考与取舍

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`base_binder.go::bindRangeCond`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/base_binder.go#L600) 将 `NOT BETWEEN` 绑定成小于下界或大于上界；普通表达式调用 [`operator_between.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/operator_between.go)。该源码另支持元组与多种类型，本阶段不移植向量执行器，而复用现有 sqlparser AST、标量比较及事务边界。
- [MySQL 比较运算符文档](https://dev.mysql.com/doc/refman/8.4/en/comparison-operators.html#operator_between)描述包含端点的范围判断。本项目复用已经存在的类型绑定与转换；MO 和 MySQL 的完整隐式转换与错误并不因复用比较器而自动对齐。
- 在上一轮 1009 文件混合报告中，290 条实际“表达式未实现”错误的 SQL 文本含 `BETWEEN`，涉及 52 份文件；这些语句也可能包含其他未实现表达式或受到前置错误影响，不能将共现数当作可修复数或通过数。官方原 case/result 是主要回归依据。
- 另用无挂载临时 MO 4.2.8 和 Connector/J 比较有限 SQL；参考镜像与固定源码是否同版 **Unverified**。逐项结果和差异见[机器证据](../../compatibility/results/2026-11-12-between-probe-macos-arm64.json)，不能代替官方原 case。

## 限制

元组范围比较、数字与字符串的完整隐式转换、完整字符集和 collation、所有日期/数字混合类型及错误码仍未对齐；当前不支持的组合明确报错。简单直接投影的字段名按所测形式生成；复杂表达式和预处理结果标签仍可能有差异。已有比较器的精度、预算和类型边界继续适用。具体官方回归、工程检查及剩余差异以[回归记录](../mo-regression.md)为准，不能据此宣称完整 SQL 兼容。
