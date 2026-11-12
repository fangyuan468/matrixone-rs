# ADR 0097：有界字符串长度与拼接子集

## 决定

在现有表达式绑定及求值路径中实现 `LENGTH`/`OCTET_LENGTH`、`CHAR_LENGTH`/`LENGTHUTF8`、`CONCAT` 和 `CONCAT_WS`。长度分别计算 UTF-8 字节数和 Unicode 码点数；前者返回有符号整数，后者返回无符号整数。支持现有字符串、整数、BOOL、DATE 和 NULL 的已核对转换，浮点、DECIMAL、DATETIME、TIMESTAMP、JSON、向量及其他尚未验证的转换明确拒绝。支持普通表达式中的过滤、分组、写入和服务端预处理；并非完整 SQL 字符串函数或完整隐式转换。

`CONCAT` 任一参数为 NULL 返回 NULL；`CONCAT_WS` 的分隔符为 NULL 返回 NULL，跳过 NULL 值参数，值参数全为 NULL 时按固定源码返回 NULL。拼接逐项检查已有 4 MiB 结果预算，超限返回资源错误，不先生成超额字符串。查询原样复用已有权限、事务及取消边界；本地表达式预算与 MO 的配置和资源行为并不相同。

为避免解析器在较小线程栈上因深度嵌套终止进程，将全局 sqlparser 递归上限从 64 降至 24；这是对所有 SQL 生效的兼容限制，超限返回解析错误。函数绑定复用已验证的参数类型，避免层层嵌套时重复递归验证。定向测试中 20 层可执行、40 层被拒绝；原上限 64 下，独立 sqlparser 对 40 层输入在测试线程实际发生栈溢出，不能据此推断其他平台栈大小或性能。

独立临时服务上的 Connector/J 探针确认 20 层成功、40 层返回 `1064/42000`，随后同一连接仍可查询。另在 Apple M5、未隔离系统负载下，分别用本阶段未提交的重复验证中间二进制和修正后的 release 二进制，各执行三次相同嵌套长度查询：16 层端到端耗时中位数分别为 36.972 ms 和 0.529 ms；该本地诊断包含驱动、网络及解析，不代表 MO 对比或生产吞吐。[原始观测及二进制摘要](../../compatibility/results/2026-11-12-string-nesting-macos-arm64.json)。

视图定义持久化 SQL。旧读取器不支持这些新函数，因此在创建视图时扫描整个定义并明确拒绝；对既有视图的外层查询可以使用函数。无新增数据格式、依赖或 ABI；要在持久视图中开放新函数，须先设计并验证旧读取器门禁和升级路径。默认值仍仅支持原有字面量形态。

## 参考与取舍

- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 [`func_unary.go::Length/LengthUTF8`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_unary.go#L5862) 分别以字节及 UTF-8 码点计数；[`function_id.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/function_id.go#L929) 注册别名。复用 Rust `String::len`/`chars` 和现有 sqlparser AST；已存字符串为有效 UTF-8，不需引入另一套 Unicode 包或执行器。完整字符集、二进制字符串和 collation 未实现。
- 固定 MO 的 [`func_builtin.go::builtInConcat`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_builtin.go#L664) 及 [`func_binary.go::ConcatWs`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/function/func_binary.go#L1069) 校验两个以上参数、定义 NULL 规则；仅适配对外行为，不复制 MO 向量执行器及其无本项目预算的字符串分配。[MySQL 文档](https://dev.mysql.com/doc/refman/8.4/en/string-functions.html#function_concat-ws)描述 `CONCAT_WS` 跳过值参数中的 NULL；无挂载 MO 4.2.8/Connector-J 实测全部值为 NULL 时为空串，但固定源码在该分支返回 NULL。镜像与固定源码是否同版 **Unverified**，暂按固定源码处理，保留该差异供原 case 验证。
- 原始全量错误中，这六种函数名与“function is not implemented”共现 219 条、涉及 64 份文件；同一语句可能含其他未实现函数，不能将其全部当作可修复语句或可通过文件。具体目标和守护回归见[原始回归记录](../mo-regression.md)。

## 限制与验证

直接投影的简单函数标签按已测 MO 格式去除字符串引号并递归处理嵌套函数；带复杂表达式、限定名及服务端预处理参数的标签仍可能不同。浮点/DECIMAL 转字符串、时间与时区、二进制编码、完整错误码和所有 NULL/求值顺序未完成。Rust 定向测试覆盖多字节字符串、NULL、嵌套、分组、写入、参数、超预算及视图拒绝；真实客户端和官方原始 case 的结果以[回归记录](../mo-regression.md)和阶段机器证据为准。
