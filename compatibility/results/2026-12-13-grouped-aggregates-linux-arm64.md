# MEDIAN 和按位分组聚合：固定原件对照

基线为本地 `main` `c22b1ff4afb97b6d9211a8f004e98daccac7bc92`。候选普通 Linux arm64 二进制的 SHA-256 为 `6ff94c56714a9fc9a4747f1b8ecf3e74bd801a1c1757e01539c6e4f32f25287a`。固定 MatrixOne 源码为 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，原件与预期保持原样，测试器为 `309a0ca650e0c55e90292767fd61e4976818d66d`。基线和候选都用隔离临时库、`fixture` 用户与 `REPEATABLE-READ`；固定版 MatrixOne 对照用独立服务和测试器的 `root` 用户。

| 官方原件 | 基线匹配 | 候选匹配 | 固定 MO 匹配 | 上游忽略 | 候选退出码 |
| --- | ---: | ---: | ---: | ---: | ---: |
| `func_aggr_median.test` | 61/118 | 118/118 | 118/118 | 0 | 0 |
| `func_aggr_bitwise.test` | 43/104 | 104/104 | 104/104 | 6 | 0 |
| `func_aggr_avg.test` | 161/175 | 169/175 | — | 1 | 1 |
| `func_aggr_std.test` | 103/107 | 103/107 | — | 0 | 1 |

逐文件按保留重复次数的成功 SQL 核对，四份原件均无丢失匹配、无异常、无超时或漏报。AVG 的新增 8 条均包含按位聚合；原有混合 DECIMAL 比较等差异仍保留。标准差仍有 4 条，包括字符串类型错误诊断差异。26 项 Rust 聚合测试和 1 项中位数扩容预算测试通过。隔离 Linux `make check` 退出 0，门禁结束时复核发布二进制及静态桥摘要与冻结时一致。窗口、持久视图、角色规则、BIT 列和 DECIMAL256 中位数留待后续。

本机逐条报告在开发工作树的 `target/mo-regression/`；脱敏摘要及冻结产物摘要在 `target/aggregate-evidence/`。
