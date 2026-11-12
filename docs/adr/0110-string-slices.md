# 0110：有界字符串截取

状态：有限子集已实施；完整类型转换、字符集、视图和元数据仍有缺口。

删列阶段全量混合报告中，`SUBSTRING`/`SUBSTR`/`MID` 或 `LEFT`/`RIGHT` 与函数或表达式未实现错误共现于 23 份原文件；SQL 可能同时包含别的未实现功能或前置失败，共现不等于可修复数量。截取别名与左右截取共享字符定位、参数转换、NULL 和表达式上下文，作为一块实现。[阶段回归](../mo-regression.md)记录原 case 及守护结果。

固定 MO 源码的 [`SubStringWith2Args`、`SubStringWith3Args`、`Left` 和 `Right`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_binary.go#L5744) 使用 Unicode 码点、1 基正位置和从末尾计算的负位置；[`function_id.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/function_id.go#L874) 列出三个截取别名。[`strToSigned`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L5001) 裁剪空白并解析十进制或 `0x` 整数。隔离 MO 4.2.8 / Connector-J 探针还覆盖了位置、空值、文本与浮点转换、错误、分组和更新；该镜像与固定源码是否同版 **Unverified**。

对照了 Apache DataFusion 46.0.1 的 [`unicode/substr.rs`](https://github.com/apache/datafusion/blob/46.0.1/datafusion/functions/src/unicode/substr.rs)：它也将 UTF-8 码点位置转成字节边界，但遵循 PostgreSQL 的位置语义并依赖 Arrow 列式类型，不能直接用于 MO 的负位置和本项目的标量执行。实现采用 Rust 标准库 `str::chars` 与 `char_indices` 定位已有字符串的切片，复用现有表达式、类型、4 MiB 结果预算和事务路径，不新增依赖或复制 MO 的向量执行器。位置与长度使用检查过的转换，避免极值时整数回绕或切开 UTF-8；未将这些极值行为推定为与 MO 完全一致。

支持 `SUBSTRING`（逗号及 `FROM`/`FOR` 形式）、`SUBSTR`、`MID`、`LEFT`、`RIGHT` 的字符串、整数、BOOL、DATE 和 NULL 输入；位置与长度支持整数、有限浮点数及可解析整数字符串。参数的转换在 NULL 结果判定之前执行，避免吞掉其他参数的转换错误。持久视图内的函数和特殊 `SUBSTRING` AST 均拒绝，以免旧读取器接受不能执行的视图；普通查询、过滤、分组、更新、事务和预处理使用现有路径。

DECIMAL 等输入及位置转换、二进制字符串、完整 collation、`SUBSTRING(... FOR ...)` 缺少位置的形态仍未实现或明确拒绝。`sqlparser` 的特殊 AST 不保留原始 `SUBSTRING` 拼写大小写，聚合改写也会改变部分字段标签；其他字段的标志位与参考仍有差异。无新增 ABI 或存储格式，资源预算及取消行为沿用既有表达式边界，不等同于 MO。
