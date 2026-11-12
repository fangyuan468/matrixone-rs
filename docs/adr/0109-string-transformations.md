# 0109：有界字符串裁剪、反转和大小写转换

状态：有限子集已实施；完整字符串类型、转换与字符集仍未完成。

上一版全量混合报告中，`function is not implemented` 的失败 SQL 文本分别与 `reverse` 共现 34 条/14 份文件、`ltrim` 共现 35 条/12 份、`rtrim` 共现 33 条/12 份；一个语句可能有多个函数、其他前置失败或连锁错误，这些数字不代表可修复数。三者与 `upper`/`lower` 和别名共享字符串类型转换、NULL、表达式绑定及结果预算，作为一块实现，不将单条失败当作独立根因。

固定 MO 源码 [`func_unary.go::Ltrim/Rtrim/Reverse`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_unary.go#L5878) 分别只裁剪 ASCII 空格、按 Unicode 码点反转；[`func_builtin.go::builtInToUpper/builtInToLower`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_builtin.go#L3587) 使用 Go 的简单 Unicode 大小写映射；[`function_id.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/function_id.go#L1239) 包含别名。隔离 MO 4.2.8 / Connector-J 探针覆盖了多字节、`ß`、希腊文、NULL、空格、列、过滤、分组和更新；镜像与固定源码是否同版 **Unverified**。

复用现有 `string_functions` 的表达式、结果类型、隐式转换子集与 4 MiB 预算，及已锁定的 `unicode-case-mapping 0.5.0`（Unicode 15）；不引入新依赖或照搬 MO 向量执行器。Rust 标准库的完整大小写展开与 Go 简单映射不同，例如 `ß`。对包中大写多码点结果，只有单码点 titlecase 才取该值，否则保留原码点；小写取首个映射码点。提取实际实现并以本机 Go 1.25.7 的 Unicode 15 对 **1,112,064 个有效 Unicode 码点**比较，简单大/小写均一致；这是固定版本实验，不推定未来 Unicode 版本相同。[实验源码与摘要](../../compatibility/results/2026-11-12-string-simple-unicode-macos-arm64.json)和[原 case 阶段回归](../mo-regression.md#2026-11-12-字符串转换阶段回归)保留验证口径。

新函数同旧字符串函数一样拒绝用于持久视图定义，避免旧读取器接受自己无法执行的 SQL；外层查询仍可使用。浮点、DECIMAL、DATETIME、TIMESTAMP、二进制字符串、完整 collation 和隐式转换仍明确拒绝或未实现；无新 ABI 或存储格式。结果预算及取消行为沿用既有表达式边界，资源模型不等同 MO。
