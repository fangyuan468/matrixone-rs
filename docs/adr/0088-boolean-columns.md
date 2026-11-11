# ADR 0088：布尔列的有限纵向路径

日期：2026-11-12。状态：已实施有限子集。

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的
[`pkg/sql/util/eval_expr_util.go::SetInsertValueBool`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/util/eval_expr_util.go)
对直接识别的 INSERT 整数字面量采用 `== 1`；
[`pkg/sql/plan/function/func_cast.go::numericToBool`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go)
采用 `!= 0`，[`pkg/container/types/tools.go::ParseBool`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/types/tools.go)
处理字符串。隔离 MO 4.2.8 和 Connector/J
实测普通 INSERT 的 `2` 为 false，而预处理 `setLong(2)` 及 `WHERE b=2` 为 true；
本地镜像摘要为 `sha256:eec6cee1ab0d1ddaa5c81cbc9d79ef6a59ecf13f2b5835631ef3b03ee6822fc6`，
参考镜像与固定源码是否同版为 Unverified。

当前 sqlparser 绑定会把参数替换为普通字面量并丢失来源；不引入可能被 SQL 伪造的内部
AST 标记。布尔赋值先支持 NULL、0、1、布尔字面量、字符串和有限浮点；其他整数字段值
明确拒绝，直到参数来源可安全保留。布尔比较按非零整数转换；不把 BOOL 视为整数主键的
点查条件，避免 `b=2` 错过 true 行。列的分组和极值复用现有有界聚合路径。

复用现有 sqlparser、redb 和网关 `boolean` 编码，布尔值在行中使用已有的 0/1 整数；
新的 `Bool` schema 种类需要 v55 读取门禁，建表、加列和视图的格式提升与写入同事务。
已有 JSON ABI 已能表达布尔列和 0/1 值，C ABI 无需新增类型。Go 参数转换支持现有
go-mysql 解码出的窄整数，以覆盖 JDBC `setBoolean`。本次不引入额外依赖。

文本和服务端预处理的字段、读取、`setBoolean/getBoolean`、NULL、默认值、有限比较、
分组与极值由真实客户端及 Rust 测试覆盖。对照脚本使用独立临时服务与无持久挂载的
MO 容器；[86 步差分](../../compatibility/results/2026-11-12-boolean-probe-macos-arm64.json)
中 32 步完全相同，其余 54 步包括整数赋值被拒及由此引出的后续行差异、CAST 标签、
小数转换及错误等；一元正负号和 `setBoolean/getBoolean` 所测输出一致。字符串与浮点
输入只声明已测试子集，完整转换、参数来源和错误契约仍缺失。

真实 v54 程序拒读 v55 表、加列及视图；视图检查以已有 BOOL 表为前置，并不单独证明
视图操作使版本从 v54 升级。加列的故障注入和进程强杀覆盖目录、行、视图及格式的
原子恢复；失败或空 DDL 不升级。格式不降级，升级前须一致备份；真实断电、满盘及完整
迁移回退尚未验证。官方原始用例结果及工程检查以[回归记录](../mo-regression.md)和
变更记录为准；本子集不代表完整 BOOL 能力。
