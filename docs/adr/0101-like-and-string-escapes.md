# ADR 0101：字符串转义与有界 LIKE

## 决定

修正输入 SQL 的普通字符串字面量：与 MO 一样保留 `\_` 和 `\%` 中的反斜杠，其余转义仍由 sqlparser 的既有行为处理。存储视图沿用旧解析语义；新建视图在持久化前检查旧解析器可无损读取，且暂不保存 LIKE 表达式，以防旧程序打开后改变含义或无法执行。既有数据文件、ABI 和格式版本不变。

LIKE 和 NOT LIKE 接入标量表达式、过滤、连接和写入谓词，复用现有绑定和 NULL 处理；显式 ESCAPE、ANY、完整类型转换和 collation 暂不支持。ILIKE 最初仅接受 ASCII；Unicode 大小写折叠须另做行为差分。模式上限 4096 字节，单次 `value` 字节数与模式字节数的乘积上限为 16 Mi；语句内最多缓存 4 个模式，每个正则编译尺寸限 512 KiB、DFA 缓存限 256 KiB，实际内存还包括正则运行时和字符串。超限或编译失败返回资源错误；匹配前后检查取消，编译和单次匹配过程本身不能中途取消。缓存只属于当前语句执行上下文，不跨会话或租户共享；表访问仍复用现有鉴权路径。

## 参考与取舍

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`scanner.go::handleEscape`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/dialect/mysql/scanner.go#L520) 对 `%`、`_` 保留反斜杠；[`func_builtin_regexp.go::regularMatchForLikeOp`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_builtin_regexp.go#L618) 将 `%` 和 `_` 视作通配符，其他字符按字面量匹配。其执行器和优化策略未移植。
- 使用 [Rust regex](https://github.com/rust-lang/regex)（MIT 或 Apache-2.0）处理 Unicode 标量与有界正则编译，避免引入递归或无界回溯匹配器；限制和缓存由本项目执行上下文管理。正则服务于 LIKE，未开放 REGEXP SQL。
- 简单 LIKE 表达式的字段名中，字符串转义参考固定 MO 的 [`NumVal.Format` 与 `FormatString`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/parsers/tree/constant.go#L189)；复杂表达式标签仍未完全对齐。
- sqlparser 0.53 的 MySQL tokenizer 默认解码会丢弃 `\_` 和 `\%` 的反斜杠；在保留位置的 tokenizer 输出上只修正这两种普通字符串转义，不替换其 SQL 解析器。存储视图仍走旧解码，避免既有定义被重新解释。
- 全量混合报告中 `LIKE` 与 173 条“表达式未实现”错误共现，涉及 27 份原文件；SQL 中可能还有其他依赖和连锁错误，不能据此推算通过数。官方原 case/result 是主要回归依据，隔离参考服务的差分只作补充。

## 限制

持久视图中的 LIKE、非 ASCII ILIKE、显式 ESCAPE、完整类型和字符集/collation 语义、复杂表达式字段标签及超预算输入尚未对齐。具体资源阈值和官方回归以兼容性及回归记录为准；限制不会把完整 MO 能力视为已实现。
