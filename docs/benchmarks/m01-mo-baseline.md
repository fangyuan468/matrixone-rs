# M-01 固定版 MatrixOne 全量 SQL 兼容基线

## 回放退化与核心对照

**阶段 A 3a 的 8 份核心文件未观察到新增退化。** 本次逐文件的匹配、差异、忽略、异常计数与已登记口径一致。第 29 版全量的可比逐语句记录中，5 份文件有 13 条原匹配语句本次报差。以下首差行指每份文件的首条新增报差。

| 文件 | 首条新增报差行 | 固定 MO 预期 | mors 实际 | 本文件新增报差行 |
|---|---:|---|---|---|
| `function/func_aggr_avg.test` | 208 | `COUNT(distinct b)` 为 65,536 | `group/DISTINCT state exceeds 4 MiB` | 208 |
| `function/func_aggr_count.test` | 248 | `COUNT(distinct b)` 为 65,536 | `group/DISTINCT state exceeds 4 MiB` | 248 |
| `pitr/pitr_inherit.sql` | 42 | DDL 成功，tester 记为 `null` | `DDL on a history-protected table is unsupported` | 42、43、46 |
| `set/set_transaction.sql` | 3 | 语法检查成功，tester 记为 `null` | `GLOBAL transaction characteristics are not implemented` | 3、4、5 |
| `snapshot/show_recovery_window.sql` | 140 | DDL 成功，tester 记为 `null` | `DDL on a history-protected table is unsupported` | 140、141、145、146、153 |

两个聚合原例触发 4 MiB 工作状态上限。PITR 和快照原例的首差触发历史保护，随后有 `table … already exists` 的派生报差。`SET TRANSACTION` 原例首行注明只验语法接受。当前服务拒绝全局设置、重复隔离级别及未实现隔离级别，三条均计入回放差异。历史接受记录仅验证该原例的语法预期。相应入口见[会话变量实现](../../crates/kernel/src/engine/session_vars.rs)。

`operator/in_range_operator.sql` 在第 29 版通过，本次领域直跑第 510 行预期 `count(*)=800001`，实际为 `MO does not return result in 6000 ms.`，全文件有 3 条异常。同一二进制逐文件隔离重跑以 368 条全匹配通过。此项是领域直跑的运行异常。

## 受测身份

| 项目 | 实测 |
|---|---|
| 源码基线 | `a8e6e9774bc54b059e812e8c26e9910308b11d0e` |
| 冻结 `binary_sha256` | `9fcb3db7b9fcd1f15e46e2486d434d0a2d530f001476d3e7fd3d39b148faaf35` |
| `mors version` | `kernel_version=0.0.1, abi_major=15, abi_minor=3, feature_bits=31, stage=local-alpha` |
| MO 提交 | `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` |
| tester 提交 | `309a0ca650e0c55e90292767fd61e4976818d66d` |
| `tester_diff_sha256` | `7de6d54e64cfcde1f8181bf1d054facbf5e8c3dfe1efdc9fe2d0a218edf87812` |
| `tester_classes_and_jars_sha256` | `59dd596e085da34b264c4bcc6d10e1a5eafc3765d71624bdb72497c428108fc3` |
| 环境 | Darwin ARM64，Mac17,2，10 CPU，32 GiB，Rust 1.97.1，Go 1.25.7，Python 3.14.10，Java 21.0.13.0.3，Maven 3.9.16 |
| 回放配置 | `REPEATABLE-READ`，`metadata_compared=true`，每段 `--jobs 2`，域限时 180 秒，隔离单文件限时 300 秒。JDBC UTC，读限时 6,000 ms |

`domain_summary` 汇总各顶层域独立临时服务和 JVM 的正式报告。`mixed_summary` 用逐文件隔离结果替换 45 份含异常语句的领域文件结果。两个口径独立读数。领域使用 runner 既有系统会话映射，单文件隔离使用默认夹具。官方比较器计入实际与预期都报错且匹配的语句，已知问题块按上游配置忽略。

## 全局计数

| 指标 | domain_summary | mixed_summary |
|---|---:|---:|
| 文件总数 | 1,009 | 1,009 |
| 文件 `passed` | 281 | 283 |
| 文件 `failed` | 652 | 672 |
| 文件 `upstream_ignored` | 7 | 7 |
| 文件 `no_statements` | 1 | 1 |
| 文件 `abnormal` | 26 | 4 |
| 文件 `unexecuted` | 42 | 42 |
| 语句 `total` | 91,072 | 91,072 |
| 语句 `success` | 65,508 | 69,521 |
| 语句 `failed` | 18,944 | 20,357 |
| 语句 `ignored` | 796 | 796 |
| 语句 `abnormal` | 5,824 | 398 |
| `files_with_abnormal` | 45 | 19 |
| `files_without_comparison` | 74 | 51 |
| `infrastructure_error_files` | 42 | 42 |
| `timed_out_domains` | `pessimistic_transaction` | `pessimistic_transaction`（沿用域记录） |
| `blocked_domains` | `pessimistic_transaction` | `pessimistic_transaction`（沿用域记录） |

顶层域 6 个通过、65 个失败、1 个阻塞。`reported_domains=domains=72`，其中 71 个域有正式 SQL 汇总。`validation_errors=[]`。缺失预期结果 0 份，另有 1 个无同名 case 的孤立结果 `function/func_args_length.result`。`infrastructure_error_files` 与未执行文件状态可重叠。

隔离重跑 45 份选中、45 份有报告，2 份通过、43 份仍为失败状态，39 份有 SQL 差异。19 份仍含异常，隔离编排退出 `1`。无隔离超时、阻塞或独立报告基础设施错误。合并报告的 `pending_isolated_reruns=[]`，生成退出 `0`。

## 顶层域直跑

文件列的通过、失败和忽略对应正式文件状态。异常、无语句和未执行详见 `m01-report.json` 的 `files[].domain`。破折号表示无正式语句汇总。未报告文件不计入匹配。

| 域 | 状态 | 文件 | 通过 | 失败 | 忽略 | 未报告 | 语句成功 | 语句失败 | 语句忽略 | 语句异常 | 耗时秒 | 超时 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `analyze` | failed | 1 | 0 | 1 | 0 | 0 | 28 | 4 | 0 | 0 | 0.288 | 否 |
| `array` | failed | 4 | 0 | 4 | 0 | 0 | 1,171 | 101 | 0 | 0 | 0.808 | 否 |
| `auto_increment` | failed | 2 | 1 | 1 | 0 | 0 | 599 | 8 | 0 | 0 | 0.496 | 否 |
| `benchmark` | failed | 39 | 38 | 1 | 0 | 0 | 1,325 | 5 | 0 | 1 | 13.793 | 否 |
| `charset_collation` | failed | 3 | 1 | 2 | 0 | 0 | 546 | 67 | 0 | 0 | 0.551 | 否 |
| `comment` | failed | 2 | 0 | 2 | 0 | 0 | 62 | 12 | 0 | 0 | 0.283 | 否 |
| `cte` | passed | 1 | 1 | 0 | 0 | 0 | 13 | 0 | 0 | 0 | 0.224 | 否 |
| `dataXtest` | passed | 1 | 1 | 0 | 0 | 0 | 7 | 0 | 0 | 0 | 0.226 | 否 |
| `database` | failed | 7 | 2 | 5 | 0 | 0 | 180 | 22 | 1 | 0 | 0.338 | 否 |
| `ddl` | failed | 52 | 5 | 41 | 6 | 0 | 5,282 | 1,970 | 90 | 0 | 29.574 | 否 |
| `distinct` | failed | 1 | 0 | 1 | 0 | 0 | 114 | 11 | 0 | 1 | 9.068 | 否 |
| `disttae` | failed | 11 | 1 | 10 | 0 | 0 | 336 | 77 | 0 | 0 | 32.116 | 否 |
| `dml` | failed | 49 | 17 | 32 | 0 | 0 | 3,855 | 728 | 88 | 0 | 99.245 | 否 |
| `dtype` | failed | 40 | 9 | 31 | 0 | 0 | 4,580 | 1,364 | 40 | 0 | 2.778 | 否 |
| `expression` | failed | 9 | 3 | 6 | 0 | 0 | 511 | 62 | 8 | 0 | 0.503 | 否 |
| `fake_pk` | failed | 1 | 0 | 1 | 0 | 0 | 11 | 10 | 0 | 0 | 0.238 | 否 |
| `feature_limit` | failed | 6 | 0 | 6 | 0 | 0 | 124 | 60 | 0 | 0 | 0.333 | 否 |
| `foreign_key` | failed | 17 | 2 | 15 | 0 | 0 | 842 | 729 | 4 | 0 | 0.914 | 否 |
| `fulltext` | failed | 9 | 2 | 7 | 0 | 0 | 774 | 190 | 3 | 0 | 10.301 | 否 |
| `function` | failed | 231 | 106 | 123 | 1 | 0 | 11,447 | 3,226 | 225 | 0 | 84.232 | 否 |
| `geo` | failed | 21 | 0 | 21 | 0 | 0 | 54 | 355 | 0 | 0 | 1.168 | 否 |
| `git4data` | failed | 59 | 11 | 48 | 0 | 0 | 3,619 | 738 | 0 | 4 | 46.558 | 否 |
| `hint` | failed | 2 | 0 | 2 | 0 | 0 | 144 | 51 | 0 | 0 | 3.312 | 否 |
| `join` | failed | 12 | 4 | 8 | 0 | 0 | 849 | 201 | 9 | 1 | 15.923 | 否 |
| `keyword` | passed | 2 | 2 | 0 | 0 | 0 | 138 | 0 | 0 | 0 | 0.341 | 否 |
| `load_data` | failed | 15 | 6 | 9 | 0 | 0 | 575 | 296 | 2 | 0 | 1.083 | 否 |
| `log` | failed | 12 | 0 | 12 | 0 | 0 | 58 | 31 | 2 | 0 | 0.706 | 否 |
| `metadata` | passed | 2 | 2 | 0 | 0 | 0 | 34 | 0 | 0 | 0 | 0.344 | 否 |
| `mo_cloud` | failed | 2 | 1 | 1 | 0 | 0 | 85 | 91 | 0 | 0 | 0.546 | 否 |
| `operator` | failed | 12 | 3 | 8 | 0 | 0 | 1,376 | 178 | 1 | 3 | 69.746 | 否 |
| `optimistic` | failed | 22 | 8 | 14 | 0 | 0 | 2,675 | 328 | 96 | 13 | 126.949 | 否 |
| `optimizer` | failed | 21 | 1 | 20 | 0 | 0 | 638 | 280 | 13 | 8 | 174.891 | 否 |
| `pessimistic_transaction` | blocked | 42 | 0 | 0 | 0 | 42 | — | — | — | — | 180.024 | 是 |
| `pg_cast` | failed | 1 | 0 | 1 | 0 | 0 | 36 | 80 | 0 | 0 | 0.499 | 否 |
| `pitr` | failed | 6 | 2 | 4 | 0 | 0 | 362 | 144 | 0 | 0 | 1.692 | 否 |
| `plan_cache` | passed | 1 | 1 | 0 | 0 | 0 | 21 | 0 | 0 | 0 | 0.657 | 否 |
| `plugin` | failed | 1 | 0 | 1 | 0 | 0 | 5 | 34 | 0 | 0 | 0.784 | 否 |
| `prepare` | failed | 5 | 3 | 2 | 0 | 0 | 943 | 32 | 1 | 1 | 8.666 | 否 |
| `procedure` | failed | 4 | 0 | 4 | 0 | 0 | 36 | 102 | 5 | 0 | 0.282 | 否 |
| `publication_subscription` | failed | 8 | 0 | 8 | 0 | 0 | 1,288 | 258 | 0 | 0 | 0.760 | 否 |
| `qexec` | failed | 2 | 0 | 2 | 0 | 0 | 15 | 29 | 3 | 0 | 0.456 | 否 |
| `query_result` | failed | 2 | 0 | 2 | 0 | 0 | 323 | 58 | 1 | 0 | 0.395 | 否 |
| `recursive_cte` | failed | 3 | 0 | 3 | 0 | 0 | 60 | 64 | 0 | 0 | 1.099 | 否 |
| `replace_statement` | failed | 1 | 0 | 1 | 0 | 0 | 43 | 7 | 0 | 0 | 0.339 | 否 |
| `result_count` | failed | 1 | 0 | 1 | 0 | 0 | 68 | 8 | 2 | 0 | 0.235 | 否 |
| `sample` | failed | 2 | 0 | 2 | 0 | 0 | 52 | 77 | 0 | 0 | 0.395 | 否 |
| `save_query_result` | failed | 1 | 0 | 1 | 0 | 0 | 122 | 6 | 0 | 0 | 0.344 | 否 |
| `security` | failed | 1 | 0 | 1 | 0 | 0 | 129 | 21 | 0 | 0 | 6.379 | 否 |
| `sequence` | failed | 6 | 0 | 6 | 0 | 0 | 58 | 315 | 0 | 0 | 0.388 | 否 |
| `set` | failed | 4 | 2 | 2 | 0 | 0 | 44 | 12 | 0 | 0 | 0.289 | 否 |
| `snapshot` | failed | 77 | 7 | 45 | 0 | 0 | 9,606 | 2,310 | 0 | 5,790 | 38.211 | 否 |
| `sql_inject` | failed | 1 | 0 | 1 | 0 | 0 | 2 | 4 | 0 | 0 | 0.233 | 否 |
| `sql_source_type` | failed | 1 | 0 | 1 | 0 | 0 | 9 | 1 | 0 | 0 | 0.237 | 否 |
| `stage` | failed | 7 | 0 | 7 | 0 | 0 | 402 | 726 | 0 | 0 | 0.655 | 否 |
| `statement_query_type` | failed | 6 | 1 | 5 | 0 | 0 | 211 | 76 | 0 | 1 | 8.333 | 否 |
| `subquery` | failed | 4 | 1 | 3 | 0 | 0 | 1,276 | 19 | 38 | 0 | 5.972 | 否 |
| `system` | failed | 1 | 0 | 1 | 0 | 0 | 71 | 15 | 1 | 0 | 0.286 | 否 |
| `system_variable` | failed | 6 | 0 | 6 | 0 | 0 | 249 | 290 | 0 | 0 | 0.447 | 否 |
| `table` | failed | 27 | 8 | 19 | 0 | 0 | 841 | 727 | 19 | 0 | 0.813 | 否 |
| `task` | failed | 1 | 0 | 1 | 0 | 0 | 46 | 106 | 0 | 0 | 10.367 | 否 |
| `temporary` | failed | 6 | 0 | 6 | 0 | 0 | 726 | 48 | 15 | 0 | 0.623 | 否 |
| `tenant` | failed | 36 | 13 | 23 | 0 | 0 | 1,320 | 456 | 2 | 0 | 0.680 | 否 |
| `tenxcloud_xx` | passed | 2 | 2 | 0 | 0 | 0 | 122 | 0 | 0 | 0 | 0.300 | 否 |
| `time_window` | failed | 1 | 0 | 1 | 0 | 0 | 13 | 18 | 0 | 0 | 0.257 | 否 |
| `udf` | failed | 1 | 0 | 1 | 0 | 0 | 6 | 13 | 0 | 0 | 0.205 | 否 |
| `union` | failed | 1 | 0 | 1 | 0 | 0 | 49 | 1 | 0 | 0 | 0.253 | 否 |
| `util` | failed | 4 | 0 | 4 | 0 | 0 | 0 | 18 | 0 | 0 | 0.243 | 否 |
| `vector` | failed | 16 | 7 | 9 | 0 | 0 | 843 | 129 | 2 | 0 | 2.773 | 否 |
| `view` | failed | 10 | 0 | 10 | 0 | 0 | 1,464 | 704 | 96 | 0 | 6.543 | 否 |
| `window` | failed | 7 | 1 | 6 | 0 | 0 | 1,061 | 434 | 12 | 1 | 13.698 | 否 |
| `zz_accesscontrol` | failed | 26 | 6 | 20 | 0 | 0 | 1,527 | 387 | 17 | 0 | 2.270 | 否 |
| `zz_statement_query_type` | failed | 9 | 0 | 9 | 0 | 0 | 7 | 20 | 0 | 0 | 0.260 | 否 |

## 超时域

唯一超时域 `pessimistic_transaction` 的 JVM 实测 **180.024 秒**、退出 **143**。42 份文件全部未出正式报告。其中 **28** 份有 `completed_before_timeout` 记录，`isolation_1.sql` 已开始，另外 **13** 份在 tester 日志中无开始记录。28 份进度记录有 3,063 条语句，含 2,266 条成功、598 条差异、190 条忽略和 9 条异常。进度数字只供定位。

该域日志有 18 处 JDBC 超时标记。已完成的 `ddl_atomicity.sql` 耗时 29.389 秒，`isolation.sql` 耗时 21.065 秒，`insert.test` 耗时 18.822 秒。截止前最后一条进度显示 `isolation_1.sql` 第 161 行的 INSERT 等待连接 0 提交。这个证据定位了限时终止时所处的测试步骤，单条语句的性能和等待根因仍待专项复验。正式汇总保留原限时结果。

按目录核对，域根目录 32 份未报告，其中 18 份有完成日志。`clone` 2 份、`fulltext` 1 份、`snapshot` 1 份、`vector` 6 份均有完成日志且未正式汇总。

## 高频首差和 DDL 缺口

正式失败语句最多的域是 `function` 3,226、`snapshot` 2,310、`ddl` 1,970、`dtype` 1,364 和 `git4data` 738。下表对领域 `first-mismatches.json` 的 678 条首差按实际诊断、结果头和 SQL 类型归类。每文件一条首差，语句数与文件数相同。SQL parser 和错误诊断类分别保留实际提示，tester 文本缺少线协议错误码或 SQLSTATE 时仅按报文分类。对象或列缺失亦可能来自前置 DDL 失败。

| 首差归因 | 类别 | 首差语句 | 影响文件 | 典型实际结果 |
|---|---:|---:|---:|---:|
| `SQL parser error` | 语法识别差异 | 107 | 107 | `analyze/explain_phyplan.sql` L18 `SQL parser error: You have an error in your SQL syntax` |
| `function is not implemented` | 功能缺口 | 98 | 98 | `ddl/drop_if_exists.sql` L56 `function is not implemented` |
| `结果列名、类型或宽度` | 元数据 | 57 | 57 | `ddl/alter_publish_subscribe_table.sql` L36 `➤ Table[12,-1,0]  ¦  Create Table[12,-1,0]` |
| `SQL statement is not implemented` | 功能缺口 | 34 | 34 | `charset_collation/charset_collation_basic.sql` L8 `SQL statement is not implemented` |
| `夹具连接或运行异常` | 基础设施 | 33 | 33 | `benchmark/tpcds/01_issue_24208.sql` L29 `MO does not return result in 6000 ms.` |
| `对象或列缺失` | 对象绑定或前置失败 | 28 | 28 | `dml/show/show7.sql` L8 `Unknown database system` |
| `type … is not implemented` | 类型功能缺口 | 19 | 19 | `dtype/bit.sql` L8 `type BIT(10) is not implemented` |
| `system variable assignment is not implemented` | 功能缺口 | 16 | 16 | `ddl/mysql_ddl_4.sql` L9 `system variable assignment is not implemented` |
| `同列头下的值、顺序或行数` | 结果行为 | 14 | 14 | `database/drop_database.test` L10 `➤ Database[12,0,0]` |
| `expected create in snapshot statement` | 行为或错误诊断 | 12 | 12 | `git4data/branch/pick/pick_1.sql` L20 `expected create in snapshot statement` |
| `statement contains unsupported clauses` | 功能缺口 | 11 | 11 | `fulltext/fulltext.sql` L88 `statement contains unsupported clauses` |
| `data branch requires a persistent primary-key table without foreign keys` | 行为或错误诊断 | 7 | 7 | `git4data/branch/diff/diff_10.sql` L113 `data branch requires a persistent primary-key table without foreign keys` |
| `cross-database foreign keys are not implemented` | 功能缺口 | 6 | 6 | `foreign_key/fk_foreign_key_checks5.sql` L12 `cross-database foreign keys are not implemented` |
| `internal error: do not have privilege to execute the statement` | 行为或错误诊断 | 5 | 5 | `snapshot/snapshot_restore_cluster_table.sql` L2 `internal error: do not have privilege to execute the statement` |
| `only ROW_NUMBER window functions are implemented` | 功能缺口 | 5 | 5 | `function/func_cume_dist.sql` L46 `only ROW_NUMBER window functions are implemented` |
| `predicate must be an integer or boolean expression` | 行为或错误诊断 | 5 | 5 | `dml/select/select.test` L60 `predicate must be an integer or boolean expression` |
| `query shape is not implemented` | 功能缺口 | 5 | 5 | `distinct/distinct.sql` L58 `query shape is not implemented` |
| `table function is not implemented` | 功能缺口 | 5 | 5 | `function/table_func_metadata_scan.sql` L1 `table function is not implemented` |
| `Duplicate entry '1' for key 'a'` | 行为或错误诊断 | 4 | 4 | `optimistic/rollback_stmt.sql` L18 `Duplicate entry '1' for key 'a'` |
| `column option is not implemented` | 功能缺口 | 4 | 4 | `charset_collation/charset_collation_advanced.sql` L15 `column option is not implemented` |

`ddl_error_clusters` 来自 mixed 实际选用的 `CREATE TABLE` / `ALTER TABLE` 错误记录。它按语句聚类，带精度或 DEFAULT 的子类可与上层标签重叠。

| DDL 实际错误 | 语句 | 文件 |
|---|---:|---:|
| `ALTER TABLE operation is not implemented` | 171 | 15 |
| `cross-database foreign keys are not implemented` | 65 | 23 |
| `column option is not implemented` | 55 | 5 |
| `type year is not implemented` | 55 | 2 |
| `CREATE TABLE AS with explicit column definitions is not implemented` | 34 | 1 |
| `type UUID is not implemented` | 19 | 11 |
| `type datalink is not implemented` | 18 | 9 |
| `type geometry is not implemented` | 15 | 7 |
| `type ENUM('a', 'b', 'c') is not implemented` | 14 | 8 |
| `type ENUM('1', '2', '3', '4') is not implemented` | 12 | 12 |

## 阶段 A 3a 逐文件核对

历史 3a 是 Linux ARM64 的单文件夹具，记录在 `b762c685`。本次从域直跑取数，八份均无异常或基础设施标记，mixed 口径下的八份记录相同。历史文档保存全部计数、`leftjoin` 的差异行清单及 `view`、`prepare` 的首差范围。逐行核验受历史留存粒度约束。 [3a 补修回放](../compatibility.md)

| 文件 | 历史 成功 / 失败 / 忽略 | M-01 成功 / 失败 / 忽略 / 异常 | 核对结果 |
|---|---:|---:|---:|
| `join/rightjoin.sql` | 16 / 0 / 0 | 16 / 0 / 0 / 0 | 全匹配 |
| `join/fullouterjoin.sql` | 90 / 0 / 0 | 90 / 0 / 0 / 0 | 全匹配 |
| `join/leftjoin.sql` | 56 / 12 / 0 | 56 / 12 / 0 / 0 | 12 个既有差异行完全相同，首差 L23 的计划 `Project` 对 `Project(cols=1)` |
| `join/markjoin.sql` | 14 / 0 / 0 | 14 / 0 / 0 / 0 | 全匹配 |
| `dml/update/update_multiple_table.sql` | 76 / 0 / 0 | 76 / 0 / 0 / 0 | 全匹配 |
| `dml/delete/delete_multiple_table.sql` | 89 / 0 / 2 | 89 / 0 / 2 / 0 | 实比全匹配，保留上游 #5219 两条忽略 |
| `view/view-from-subquery.sql` | 130 / 17 / 0 | 130 / 17 / 0 / 0 | 17 条既有差异，首差仍为 L68，预期建立视图成功，实际 `view query is not implemented` |
| `prepare/prepare_all.sql` | 280 / 14 / 1 | 280 / 14 / 1 / 0 | 14 条既有差异，首差仍为 L36，预期 int64 越界诊断，实际返回 `pk/ui/si` 结果头。保留上游 #7278 一条忽略 |

## 历史全量对照

第 29 版修订在同一固定 MO 与 tester 上报告 **226 / 1,009** 份通过，**134** 份未报告，语句为 **56,117 成功 / 19,830 失败 / 599 忽略 / 5,804 异常**。该版冻结摘要为 `721071976c64aab5590bd89298f8ad25a9e36a33cdc62e50118e63f0689017e0`。历史 TSV 与实际目录的 `summary.json` 经读回对照，固定输入逐文件摘要一致。历史归档可从 `4e1122f9:compatibility/results/2026-12-12-official-sql/` 提取。 [兼容矩阵](../compatibility.md)

M-01 域直跑保留第 29 版 224 份通过，另外 1 份变为失败、1 份出现异常。此前失败的文件中 31 份本次通过。此前未报告的文件中 26 份通过、66 份失败、42 份仍未报告。全局语句总量随覆盖变化，逐语句对照使用原 case/result 摘要、夹具、隔离级别、比较器、正式计数和日志。比较时排除 134 份缺正式计数的文件，以及 42 份含异常或语句覆盖不同的文件。重复 SQL 按行号和匹配次数核对。13 条新增报差的预期、实际和原始 run 标签保留在 `historical-v29-comparison.json` 和 `historical-v29-row-validation.stdout`。

## 复验与限制

从源码基线另建工作树，在工作树根目录使用 [开发门禁](../development-gates.md#3-用-mo-原始文件验一个候选) 的普通 `make build`。检查 `upstream/matrixone.toml` 锁定的 MO 提交、`cases`/`resources` 状态、tester 提交和两项 Java 自检。正式结果和逐域日志对应以下命令。复跑时给 `SUITE`、`ISO` 使用新标签。

```bash
export PATH="/opt/homebrew/opt/python@3.14/libexec/bin:/opt/homebrew/bin:$PATH"
MO=/Users/fangyuan/code/matrixone
TESTER=/Users/fangyuan/code/matrixone-rs/target/mo-tester
SUITE=m01-suite-a8e6e977
ISO=m01-isolate-a8e6e977
E=target/m01-mo-full-baseline
mkdir -p "$E"
python3 scripts/prepare_mo_tester.py --destination "$TESTER"
make build
./bin/mors version
shasum -a 256 bin/mors
python3 scripts/mo_regression_suite.py --mo-source "$MO" --tester-source "$TESTER" \
  --label "$SUITE" --jobs 2 --timeout 180 --transaction-isolation REPEATABLE-READ
python3 scripts/mo_regression_isolate.py --mo-source "$MO" --tester-source "$TESTER" \
  --suite-label "$SUITE" --label "$ISO" --jobs 2 --timeout 300
python3 scripts/mo_regression_report.py --suite-label "$SUITE" --isolated-label "$ISO" \
  --mo-source "$MO" --output "$E/m01-report.json"
```

本次 `prepare-tester`、`make build`、`mors version` 和 JSON ABI 核验均退出 `0`。三段正式命令退出码依次为 `1 / 1 / 0`，身份与完整性校验均退出 `0`。最初的 ABI 文本匹配命令退出 `1`，随后直接解析版本 JSON 确认三项 ABI 值。构建日志保留第三方 RocksDB 警告和 macOS 链接版本警告，构件已在本机回放。

`target/m01-mo-full-baseline/` 保存命令 stdout、stderr 和真实退出码，以及 `m01-report.json`（SHA-256 `f6d2ea835714266afdb9b76977b0d0b9b65b07e71d05e20fff202b47f1884afa`）、首差聚类、历史逐句对照和最终提交。`target/mo-regression/m01-suite-a8e6e977/` 保存 `summary.json`、`domains.json`、`files.json`、`first-mismatches.json` 和冻结二进制。各域和隔离子目录保留 tester 与服务原始日志。

文档门禁中 diff、清单检查、81 项 Python unittest、M-01 相对链接检查、代码目录空 diff、官方用例和资源状态检查及 stray 文件检查均退出 `0`。

原始 MO 输入、比较器与生产及测试代码的 diff 均为 0。正式范围为 72 个顶层域、1,009 份原例，单独记录上游忽略、异常和未报告覆盖。本次只运行 `REPEATABLE-READ`，未运行 `READ-COMMITTED` 全量、性能 benchmark、`make check` 或 `make check-docker`。`benchmark` 域执行的是官方 SQL 正确性用例。新增和修改的 M-01 相对链接均通过校验，原有 686 处断链的基线审计保留在 `links-base-audit.stdout`。
