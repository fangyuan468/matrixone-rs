# 第二路后续能力筛选与集成交接

本轮在 `cj/full-case-attribution` 的 `e32fca22d6b5ad21790d41e377f7e20b56ec8571` 上只读筛选，未新增 SQL 实现。**Confirmed：** 下列较大的候选分别涉及当前禁改的语句分派、会话生命周期、数据定义、写入或目录路径，不能只靠可写文件正确完成。依据本轮检查的证据，没有发现可在现有限制内独立交付的高覆盖能力块；这不构成对仓库全部潜在能力的穷尽证明。已有功能仍未集成主线。

## 证据与计数口径

数据来自既有[全量去重总账](mo-case-ledger.md)及其[机器文件](../compatibility/results/2026-11-12-full-case-ledger-macos-arm64.json)，机器文件 SHA-256 为 `ebc9d6df02c689ba4a3e791bc5916dd8bc1f7a4c224f3406110947ef72f53e77`。它对应代码基线 `7e1fef5c276b872c3db73c7a207f678ac180dce2` 和二进制 `bcdaf8c9dbb36a495cc8ff8030cb10135bcb871e8dc276ad42c2c49b7f9e3153`，不是本轮二进制的回归结果。固定 MO 源码 HEAD 已核对为 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。

本轮从总账中选择文件互斥状态为 `failed`、且首差标签属于其他不支持、其他错误、语句分派、语句形状、关系缺失、未分类差异、表引用、表达式分派、UDF 目录缺失或语句记录缺失的 361 份文件；每份只取总账已选的一条首差。对这些记录，读取总账指定的 `artifact`，核对来源文件 SHA-256，以及原始 SQL、期望和实际内容各自的 SHA-256。来源为 `target/` 的从主线工作树只读核对，其余从 `/Users/fangyuan/.grok/logs/mo-rust-collab-evidence-20261112/` 的证据副本读取。临时 `target` 产物可能被清理；机器文件保留其路径和哈希，但哈希本身不能重建原始内容。

下表是首差现象的再细分，并非对各文件全部语句的归因；不同候选的文件和历史测试批次不能简单相加，更不能把数字当作预计新增通过文件数。其余候选没有完成足以支持实现决策的语义分析，标为 **Unverified**。先前对 167 份解析错误首差的分解见[会话设置说明](mo-session-settings.md#路径选择)：数据分支、命名快照和建表变体需要分别处理，本轮不重复该分析。

| 候选及已观察首差 | 代码和固定 MO 证据 | 本轮冲突与结论 |
| --- | --- | --- |
| 表约束拒绝 22 份；列选项拒绝 18 份。按 `other_unsupported_observed` 的实际报错精确匹配。 | [schema.rs](../crates/kernel/src/schema.rs) 分别在列选项和表约束的未支持分支拒绝；`dml/delete/delete_index.test:6` 是唯一索引，`foreign_key/fk_foreign_key_checks4.sql:7` 是外键，`ddl/generated_column.sql:10` 是生成列，`comment/comment.sql:8` 是列注释。 | 同一报错含不同语义，不能当成一个补丁。真实约束至少需相应 schema、写入及元数据行为；`schema.rs`、`write.rs` 等均禁改。 |
| 临时建表 12 份。仅计 `statement_shape_guard` 下首差 SQL 以 `CREATE TEMPORARY TABLE` 开头的文件。 | 例：`table/temporary_table/temp_session_isolation.sql:7`，SQL SHA-256 `de2717adc55cad57e9ddb9182b96158e6ddd44800aaa2c824a986a85a71750e3`。本项目 [sql.rs](../crates/kernel/src/sql.rs) 比较受支持的重建 AST，并在普通建表路径调用 schema；[engine.rs](../crates/kernel/src/engine.rs) 拥有会话及释放，[write.rs](../crates/kernel/src/write.rs) 将普通表写入持久目录。MO `pkg/frontend/session.go:135,347,744` 管理会话映射和关闭清理，`pkg/frontend/compiler_context.go:492` 解析映射，`pkg/sql/compile/ddl.go:1213` 处理实际建表。 | 需要会话隔离、名称解析及关闭清理等真实生命周期；上述本项目 owner 均禁改。放开语法或把临时表当永久表会改变可见行为。 |
| 索引：语句分派拒绝中 7 份首差为 `CREATE INDEX` 或带修饰的 `CREATE … INDEX`；先前解析错误首差中另有 7 份 `CREATE INDEX` 语句形状。 | `ddl/secondary_index_create.sql:4` 是普通索引，`ddl/create_index.sql:7` 是唯一索引；[sql.rs](../crates/kernel/src/sql.rs) 的未匹配语句分派拒绝这些语句，建表内索引也受 [schema.rs](../crates/kernel/src/schema.rs) 约束。MO `pkg/sql/compile/ddl.go:2082` 的 `CreateIndex` 处理目录锁、表及索引结构。 | 普通、唯一及其他索引不能假装建成；真实索引及约束需触及禁改的 SQL、schema、写入或存储路径，也不能据首差推断完整文件可通过。 |
| `system.statement_info` 缺失首差 11 份；`mo_catalog.mo_user_defined_function` 缺失首差 7 份。 | MO `pkg/bootstrap/versions/v4_0_0/cluster_upgrade_list.go:211` 与 `pkg/util/trace/impl/motrace/report_statement.go` 涉及语句、事务、账号、状态和统计记录；`pkg/frontend/predefined.go:98`、`pkg/frontend/authenticate.go:1093` 保存 UDF 定义及其生命周期。当前系统关系读取分派位于 [view_query.rs](../crates/kernel/src/engine/view_query.rs) 和 [storage.rs](../crates/kernel/src/storage.rs)。 | 不能以空表或伪造数据掩盖差异；真实记录/目录和函数生命周期需要跨受保护的执行、会话、存储及目录 owner。每份首差是否还含前置连锁 **Unverified**。 |
| 角色名不支持 4 份，其中 3 份首差为 `DROP ROLE IF …`。 | `tenant/privilege/create_role_case_insensitive.sql:2` 的名字包含 `$` 和 Unicode；[roles.rs](../crates/kernel/src/engine/roles.rs) 在真实角色操作中校验名称并处理授权和事务。 | 属于持久角色标识符及权限路径，不能绕过 owner 在可写的 SQL 包装层伪装成功；`roles.rs` 禁改，标识符也由主线处理。 |

临时表的 12 份文件为：

```text
table/temporary_table/simple_test.sql
table/temporary_table/temp_alias_binding.sql
table/temporary_table/temp_session_isolation.sql
table/temporary_table/temp_table_index.sql
table/temporary_table/various_test.sql
table/temporary_table/various_test2.sql
temporary/temporary_table_advanced.sql
temporary/temporary_table_basic.sql
temporary/temporary_table_index.sql
temporary/temporary_table_limitation.sql
temporary/temporary_table_operations.sql
temporary/temporary_table_session.sql
```

其他分派拒绝簇还包含不同 SQL 语法；如表引用和表达式分别落在 [sql.rs](../crates/kernel/src/sql.rs)、[bind.rs](../crates/kernel/src/bind.rs)、[query.rs](../crates/kernel/src/query.rs) 等受保护入口。不能把它们按首差标签合成一个高覆盖能力，也不能证明每个标签下所有问题都有相同根因。

## 验证边界

本轮没有实施候选能力，因此没有做代码实验、新二进制、官方原 case 或守护回归；通过、失败、上游忽略、异常、未执行及基础设施错误在本轮均为**未评估**，不能写成零或从旧结果相加推导。本轮也未运行 `make check` 或 `make inventory`；本次仅新增筛选说明和变更记录。

最近一次[信息目录局部回归](mo-information-schema-tables.md#官方原文件与守护)使用代码提交 `e84a8646743fe52bbefe12941cbda96b1a58c2e4` 的二进制，24 份互斥分类是 16 完整通过、3 已比较范围匹配但含上游忽略、4 不一致、0 整文件忽略、0 异常、0 文件级未执行、1 清理基础设施错误；19 份既有守护的已比较范围未退化。那是既有结果，不是本轮重跑结果，也不能代表集成后的主线。上游忽略始终不能算完整通过；测试器连接连锁和基础设施错误也不能算功能通过。

只读检索时，曾将不存在的 MO 文件 `pkg/frontend/function.go` 作为 `rg` 输入，命令退出 2；随后以 `rg -l` 定位并核对了 `mysql_cmd_executor.go` 和 `authenticate.go`。对本项目临时表字面词的 `rg` 检索无命中并退出 1，随后沿普通建表 AST 校验、会话和写入路径核对。两者均为检索结果，不是测试通过或失败的结论。

一次只读机器摘要检查将整数 `guard_files` 误当数组，`len()` 触发 `TypeError` 并退出 1；按实际结构修正后，24 份文件分类、19 份守护和空的退化列表核对通过。

## 待主线串行集成

只读核对时主线 HEAD 为 `b309b822b5395a89416dd9587b93885c490f9272`，日期列等改动仍在其工作区；不应从该状态推断集成后结果。等主线当前轮完成并提交后，由主线按实际状态串行处理：

1. 接收去重总账 `3d11fac2110fae21882c262a1ebc2e590334177b`，保留其基线、原始来源和独立分类口径。
2. 接收会话设置：已验证代码 `1a55992a574e862d62459a3108999510c4378f5c`，交接 `93e56dcb3be15f7d60183ce3a25a64aaae6dce7e`；实现边界为 `engine/session_vars.rs`、`engine/session_prepare.rs`、定向测试及配套证据，详见[会话设置交接](mo-session-settings.md#主线集成边界)。
3. 接收信息目录五列：已验证代码 `e84a8646743fe52bbefe12941cbda96b1a58c2e4`，交接 `e32fca22d6b5ad21790d41e377f7e20b56ec8571`；实现边界为 `engine/relation_catalog.rs`、`role_inheritance.rs`、`roles.rs`、`view_query.rs`、`storage.rs`、`views.rs` 及定向测试，详见[信息目录交接](mo-information-schema-tables.md#主线集成边界)。
4. 主线人工合并变更记录、兼容矩阵和代码清单，处理 ADR 编号冲突：本分支会话设置 0081 与主线 CHAR 0081 冲突；本分支信息目录 0084 与主线未提交的日期列 0084 冲突；功能 A 的 0080 与主线整数 0080 也需协调。集成时须再次核对实际编号及并行文件变动。
5. 集成后检查会话与事务、当前租户隔离、历史同名物理库权限、重启和持久视图，并串行复跑相关官方原文件及 19 份既有守护的已比较范围；其中 3 份含上游忽略。主线再按需要安排全量守护及项目要求的完整检查，单列未执行、异常和基础设施错误。已有各阶段数字不能相加充当集成验收。

本轮文件边界仅为本说明及 `CHANGELOG.md`，没有改动已交付的设置或信息目录实现，也没有改动任何本轮禁改文件。
