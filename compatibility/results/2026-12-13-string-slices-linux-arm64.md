# SUBSTRING、SUBSTR 和 MID：固定原件对照

基线为本地 `main` `b9e0faea45cce9178cb5f943441678be80ad9166`。候选普通 Linux arm64 二进制的 SHA-256 为 `8b6c9ddc085fdfabdd495b41fd1a2bb2c91c2ab52090a56b99d5a3652b75306f`，定向复验源码树为 `25d0452f003d01aa5c414516afc1d186d607df3e`。固定 MatrixOne 源码为 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，测试器为 `309a0ca650e0c55e90292767fd61e4976818d66d`。原件和预期保持原样，启用严格字段元数据比对；基线和候选都用独立临时库、`fixture` 用户与 `REPEATABLE-READ`。

| 官方原件 | 基线匹配 | 候选匹配 | 固定 MatrixOne 匹配 | 候选退出码 |
| --- | ---: | ---: | ---: | ---: |
| `func_string_substring.test` | 177/259 | 259/259 | 259/259 | 0 |
| `func_string_left.sql` | 100/100 | 100/100 | — | 0 |
| `func_string_right.test` | 28/28 | 28/28 | — | 0 |

逐文件核对包含重复语句的成功记录。候选新增 82 条匹配，无丢失匹配、忽略、异常、超时或漏报。`SUBSTRING` 原件另与既有的固定 MatrixOne 运行记录核对，成功记录一致；该参考记录使用独立服务和测试器的 `root` 用户，参考二进制 SHA-256 为 `8c7e1b307d2b5bd7a41889fa10c03876660bb72b50e90309a1e5b7bf16ead902`。

`string_slices` 与 `binary_columns` 共 17 项 Rust 测试通过，1 项原有忽略。34 项 Go 网关 `-race` 测试通过，覆盖普通和预处理查询、空结果列元数据、无计划宽度的回退路径、文本与二进制近邻行为。复验前后普通二进制与 Rust 静态库摘要一致。本次执行定向回归；完整 `make check` 和 MatrixOne 全量套件未执行。

本机逐条报告在 `target/mo-regression/`，构建摘要、日志与退出码在 `target/substring-evidence/`。
