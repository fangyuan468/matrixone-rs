# ADR 0116：有限数值 CAST

日期：2026-11-13。状态：整数和浮点子集已实施，完整转换待继续。

2026-11-13 未提交接续：DECIMAL 来源可显式转已有整数/浮点类型；DECIMAL 目标接入文本、整数、BOOL、DECIMAL 和直接十进制字面量。设计、当前验证及限制见 [ADR 0119](0119-string-expansion.md#字符串数值转换及位运算共同依赖接续中)，下文保留原阶段决定与历史结果；完整转换仍未完成。

## 决定

在现有表达式绑定及求值路径实现显式数值 `CAST`：目标为无显示宽度的有符号或无符号 TINYINT、SMALLINT、MEDIUMINT、INT、BIGINT、SIGNED、UNSIGNED，以及 FLOAT、DOUBLE、REAL；SIGNED/UNSIGNED 后可带 INT 或 INTEGER。输入支持 NULL、整数、布尔、浮点和字符串；仍拒绝 DECIMAL、日期时间、JSON、向量等尚未核实的来源。别名仅在 CAST 的类型位置归一化，字符串、其他 SQL 位置以及旧持久定义解析不改变。

整数文本按完整值解析、去除两端空白、支持 `0x` 前缀，无符号文本不接受正负号，无效输入和溢出报错；整数间转换检查目标范围。有限浮点转整数按远离零的方式处理中间值；负浮点转无符号暂拒绝。文本转浮点使用完整字符串，解析错误和溢出映射为零；非有限特殊值、以可选符号加 `0x` 开头或包含下划线的文本暂拒绝。固定 MO 使用 Go 的 `strconv.ParseFloat`，其中十六进制浮点和合法数字分隔符可成功解析；Rust 标准库不支持这些语法，明确拒绝可防止将有效输入静默变成零，包含下划线的无效文本也因此尚不能按 MO 映射为零。数值转 FLOAT 使用 f32 舍入，范围不支持时拒绝。与列赋值的文本前缀转换保持独立，不改变既有列写入契约。预处理、查询、过滤和 INSERT SELECT 复用既有类型、权限及事务路径；持久视图含此类 CAST 时拒绝创建，避免旧程序读取不能执行的定义。不增加依赖、存储格式或 ABI。

范围并非完整 MO 转换：带宽度/精度的 CAST、二进制字面量、DECIMAL、日期时间、负浮点转无符号和所有非有限值尚未完成；MEDIUMINT 沿用本项目现有 32 位范围。部分复杂表达式的结果标签和错误文案、浮点极值及准备阶段行为仍可能不同。系统使用有限结果和扫描预算，CAST 本身不解除这些限制。

## 参考与取舍

- 固定 MO [`pkg/sql/parsers/dialect/mysql/mysql_sql.y`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/mysql_sql.y) 的 `mo_cast_type` 和 `integer_opt` 定义 SIGNED/UNSIGNED 别名与 64 位结果。[`pkg/sql/plan/function/func_cast.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_cast.go) 的 `strToSigned`、`strToUnsigned`、`strToFloat`、`floatToInteger` 和 `overflowForNumericToNumeric` 是转换及边界参考；原 `function/func_cast.test/.result` 对无效整数字符串、负数及溢出的预期与固定源码相互印证。这里适配已有 `Cell` 和单行求值，未复制 MO 向量执行器，也没有复用行为不同的列赋值转换。
- 锁定的 [sqlparser 0.53.0](https://github.com/apache/datafusion-sqlparser-rs/tree/v0.53.0) 已支持普通 CAST 和多数列类型，但不解析 `SIGNED INTEGER`；只在当前解析器识别的 CAST 末尾组合类型 token，不替换依赖或对 SQL 字符串做正则重写。
- 查看本机 [Apache Arrow Rust 54.3.1 `arrow-cast` 的 `CastOptions`](https://github.com/apache/arrow-rs/blob/54.3.1/arrow-cast/src/cast/mod.rs)：其默认 `safe` 把转换失败变成 NULL，可配置成错误；但目标是本项目标量值且 MO 的字符串、边界和错误与 Arrow 默认不相同。当前没有 Arrow 执行边界，引入整套数组依赖不能直接满足该契约，故复用 Rust 标准库数值解析、类型范围和现有执行器。

## 验证与差异

最终二进制下，官方原 `function/func_cast.test` 同夹具从 48 匹配/74 不一致变为 68/54，新增匹配 20 次、丢失 0 次，仍失败；匹配含预期错误和清理，不等于新增功能数。其他目标和守护范围见[原用例回归](../mo-regression.md#2026-11-13-数值-cast-阶段回归)。Rust 测试覆盖 NULL、边界、错误、解析隔离、嵌套表达式、参数、视图拒绝和 INSERT SELECT 失败原子性；真实 MySQL 客户端测试预处理参数、返回类型及错误。最终 `make check` 返回 0，43 项按条件忽略。

隔离无挂载 MO 4.2.8 / Connector-J 的 29 步补充探针，旧版和最终版分别有 26、22 步完整输出不同；镜像是否对应固定源码 **Unverified**。该镜像对 `'-1'` 转无符号及无效/溢出整数文本使用回绕、截取或饱和，与固定源码和原 result 不同；浮点列 2.5 转 SIGNED 在镜像返回 2、最终版返回 3。最终版的整数 wire flags 和部分错误文本也有差异。[最终逐步证据](../../compatibility/results/2026-11-13-numeric-cast-final-probe-macos-arm64.json)保留初版参考来源，不替代官方原 case。
