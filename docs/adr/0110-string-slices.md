# 0110：有界字符串截取

状态：有限子集已实施；完整类型转换、字符集、视图和元数据仍有缺口。

删列阶段全量混合报告中，`SUBSTRING`/`SUBSTR`/`MID` 或 `LEFT`/`RIGHT` 与函数或表达式未实现错误共现于 23 份原文件；SQL 可能同时包含别的未实现功能或前置失败，共现不等于可修复数量。截取别名与左右截取共享字符定位、参数转换、NULL 和表达式上下文，作为一块实现。[阶段回归](../mo-regression.md)记录原 case 及守护结果。

固定 MO 源码的 [`SubStringWith2Args`、`SubStringWith3Args`、`Left` 和 `Right`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_binary.go#L5744) 使用 Unicode 码点、1 基正位置和从末尾计算的负位置；[`function_id.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/function_id.go#L874) 列出三个截取别名。[`strToSigned`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go#L5001) 裁剪空白并解析十进制或 `0x` 整数。隔离 MO 4.2.8 / Connector-J 探针还覆盖了位置、空值、文本与浮点转换、错误、分组和更新；该镜像与固定源码是否同版 **Unverified**。

对照了 Apache DataFusion 46.0.1 的 [`unicode/substr.rs`](https://github.com/apache/datafusion/blob/46.0.1/datafusion/functions/src/unicode/substr.rs)：它也将 UTF-8 码点位置转成字节边界，但遵循 PostgreSQL 的位置语义并依赖 Arrow 列式类型，不能直接用于 MO 的负位置和本项目的标量执行。实现采用 Rust 标准库 `str::chars` 与 `char_indices` 定位已有字符串的切片，复用现有表达式、类型、4 MiB 结果预算和事务路径，不新增依赖或复制 MO 的向量执行器。位置与长度使用检查过的转换，避免极值时整数回绕或切开 UTF-8；未将这些极值行为推定为与 MO 完全一致。

支持 `SUBSTRING`（逗号及 `FROM`/`FOR` 形式）、`SUBSTR`、`MID`、`LEFT`、`RIGHT` 的字符串、整数、BOOL、DATE 和 NULL 输入；位置与长度支持整数、有限浮点数及可解析整数字符串。参数的转换在 NULL 结果判定之前执行，避免吞掉其他参数的转换错误。持久视图内的函数和特殊 `SUBSTRING` AST 均拒绝，以免旧读取器接受不能执行的视图；普通查询、过滤、分组、更新、事务和预处理使用现有路径。

DECIMAL 等输入及位置转换、二进制字符串、完整 collation、`SUBSTRING(... FOR ...)` 缺少位置的形态仍未实现或明确拒绝。`sqlparser` 的特殊 AST 不保留原始 `SUBSTRING` 拼写大小写，聚合改写也会改变部分字段标签；其他字段的标志位与参考仍有差异。无新增 ABI 或存储格式，资源预算及取消行为沿用既有表达式边界，不等同于 MO。

## 2026-12-13 固定版重载和结果列

补充 [ADR 0119](0119-string-expansion.md) 的二进制和十进制切片。固定 MO f964de9b 的 `pkg/sql/plan/function/list_builtIn.go` 第 3319 行定义七个重载。固定服务实测，括号不影响类型，非空文字与 NULL 选默认 VARCHAR，空文字与 CHAR 列选默认 CHAR(255)。真正的 TEXT 列仅三参选 TEXT。二进制列两种参数个数均返回 BLOB。三种别名及 FROM/FOR 语法共用绑定规则，复用条件表达式已有的文字类型推断，保留现有存储字段和视图类型。结果列在准备时确定，不能依据返回行推断。

固定服务的 BLOB 直接列、CAST、UNHEX、派生列、分组和空结果实测均为类型 252、宽 0、字符集 63，TEXT 为 252、宽 0、字符集 33。`pkg/container/types/types.go` 第 646 行给变长类型设置对象大小而不设显示宽度，`pkg/defines/type.go` 的 GetLength 对计划宽度乘三。Rust 用已有 Column.length 传 TEXT 和 BLOB 的计划宽度，Go 检查乘法范围，旧 ABI 未给宽度时保持原回退。物理容量、包预算、目录与持久格式不变。`base_binder.go` 第 2329 行和 `make.go` 第 540 行将字节文字按空与非空选择字符重载，保留实际二进制列和显式转换的区别。
