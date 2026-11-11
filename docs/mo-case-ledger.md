# 2026-11-12 官方原 case 文件级去重总账

本记录覆盖 1009 份唯一的 MO 原 case，按每份文件最后一次尝试确定结果，保留此前各次尝试；后续尝试若超时，也不会悄悄沿用旧结果。[机器总表](../compatibility/results/2026-11-12-full-case-ledger-macos-arm64.json)逐文件记录 case/result SHA-256、运行标签、计数、异常标志和首差指纹。这里的“失败”是测试器观察到的不一致，不能解释为独立缺陷数量，也不能推算全量兼容率。

## 去重结论

**Confirmed**：首轮有 1009 个唯一文件；其中 234 个文件含异常语句，恰好全部进入隔离复跑。首轮 227 个文件的第一处差异是测试器无法取得有效连接，不能将它们算作 227 个功能缺陷。隔离复跑的 233 份报告中 10 份无忽略且全部匹配、223 份仍被测试器判失败；另有 1 份超时无报告。后者以 300 秒限制完成后，替换该次超时记录。

采用下述互斥主类别，合计 1009；异常、失败、忽略和预备/清理错误还作为可重叠字段保留在总表中。

| 主类别 | 文件数 | 判定 |
| --- | ---: | --- |
| `passed` | 16 | 有匹配，且无不一致、忽略、异常及预备/清理错误。 |
| `passed_with_upstream_ignored` | 3 | 已执行语句匹配，但还有上游忽略语句；忽略部分没有通过证据。 |
| `failed` | 948 | 至少一条不一致，且该次文件结果未记录异常或预备/清理错误；不代表 948 个独立功能问题。 |
| `upstream_ignored` | 7 | 整文件跳过或所有语句均为上游忽略。 |
| `abnormal` | 22 | 至少有异常语句且仍有比较；可能同时有不一致。 |
| `unexecuted` | 2 | 没有完成任何语句比较；其中一份有 12 条异常。 |
| `infrastructure_error` | 11 | 文件关联的测试预备或清理出错；可以同时有 SQL 不一致。 |

优先级为预备/清理错误、整文件上游忽略、无比较、异常、不一致、部分忽略的匹配、完整匹配。主类别只是便于加总，不能抹去交叠：最终选中记录中，978 份有不一致语句、100 份含上游忽略、23 份含异常、11 份关联预备/清理错误；这几个数字互相重叠，不能相加。9 份没有语句比较，恰为 7 份整文件上游忽略与 2 份未执行。

两份未执行分别是首轮零比较的 `function/udf.sql`，以及隔离复跑仍为 0 匹配、0 不一致、12 异常的 `git4data/clone/clone_dup.sql`。后者同时保留 `has_abnormal_statements=true`。七份上游整文件忽略为六份 `ddl/{alter_table_add_partition,hash_key_partition,partition,partition2,partition_metadata,partition_prune}.sql`（原文件 `@skip:issue#16438`），以及全部 61 条语句被忽略的 `function/func_datetime_todate.test`。

11 份预备/清理错误中，首轮 10 份未进入异常文件复跑：`dtype/jdbc-type-compatibility.sql`、`subquery/from-subquery.sql`、`subquery/subquery-with-{any,exists,in}.sql`、`system_variable/system_variables_same_acc.sql`、`view/view-from-subquery.sql`、`view/view-subquery-with-{any,exists,in}.sql`。隔离复跑新增 `optimistic/ww_conflict.sql` 的清理错误；其报告同时有 4 匹配、8 不一致。前 10 份中，测试器记录的原因包括标识符限制和活动写事务；隔离复跑清理错误记录为活动写事务冲突。这些是**测试预备或清理阶段失败**，不预判问题完全属于外部环境，也不能由此宣称文件通过。

`pessimistic_transaction/select_for_update.sql` 首次隔离尝试在 90 秒限制下无报告；300 秒限制下用时 **94.334 秒**，原报告为 322 匹配、283 不一致、38 上游忽略、0 异常。**Partially confirmed**：90 秒确实不够；这两次记录不能证明有死锁或证明并发行为正确。

## 通过项守护

首轮测试器标为通过的 9 份文件必须全部保留为守护范围，其中 3 份只守护其已比较部分：

| 原文件 | 匹配 | 上游忽略 |
| --- | ---: | ---: |
| `dataXtest/dataXtest01.sql` | 7 | 0 |
| `prepare/prepare_autoincrement.sql` | 22 | 0 |
| `set/set_keep_user_target.sql` | 15 | 0 |
| `statement_query_type/prepare.sql` | 16 | 0 |
| `tenxcloud_xx/tenxcloudtest.sql` | 6 | 0 |
| `zz_accesscontrol/password_management/password_management_system_variable.sql` | 48 | 0 |
| `function/func_starlark.sql` | 1 | 6 |
| `table/drop_table.test` | 4 | 8 |
| `window/cube.sql` | 4 | 7 |

隔离复跑恢复另外 10 份完整通过，也应加入守护：

- `tenant/privilege/create_account_case_insensitive.sql`、`tenant/privilege/create_account_case_sensitive.sql`；
- `tenant/privilege/create_user_case_insensitive.sql`、`tenant/privilege/create_user_case_sensitive.sql`；
- `tenant/privilege/owner.sql`、`tenant/privilege/owner1.sql`；
- `tenant/privilege/role5_inherit.sql`、`tenant/privilege/role6_createuser.sql`、`tenant/privilege/role_inherited_table_view_wgo.sql`；
- `tenant/role.test`。

因此是 **16 份完整通过，加 3 份部分匹配且含忽略**，不是 19 份无条件通过。隔离运行恢复这些文件的比较，不证明它们与同领域其他文件连续运行时也通过。

## 首差聚类与后续调查

下面只统计互斥主类别 `failed` 的 948 份文件，按选中尝试的第一处差异归类；每份最多进入一组。总表保留测试器行号、原始首差文件位置及 SQL/期望/实际文本的 SHA-256，不复制这些文本。共同报错是共同入口或现象，并不自动证明相同业务根因；首差也可能受前置语句影响。各组的数量不是修复后能通过的文件数。

| 首差现象 | 文件数 | 证据和界限 |
| --- | ---: | --- |
| 精确报 `function is not implemented` | 205 | **Confirmed**：`database/select_origin.sql:27` 的 `coalesce` 是一个例子；[绑定](../crates/kernel/src/bind.rs)与[执行](../crates/kernel/src/expr.rs)各有该通用拒绝分支。MO 的 `pkg/sql/plan/function/function_id.go` 登记 `coalesce` 等函数。205 项跨多种函数和测试目的，不能按一个函数或一个补丁归因。 |
| 包含解析错误信息 | 167 | **Confirmed** 为测试器实际输出模式；例如 `array/array_index.sql:29` 的 IVFFLAT 索引在 `USING` 处被解析拒绝。当前入口使用 `sqlparser` 0.53.0 的 `MySqlDialect`（[依赖](../crates/kernel/Cargo.toml)、[入口](../crates/kernel/src/sql.rs)）；MO 语法参考 `pkg/sql/parsers/dialect/mysql/`。**Unverified**：每个首差是否都是解析器自身缺口，仍须对照期望错误、语义和后续阻塞。 |
| 精确报 `system variable assignment is not implemented` | 43 | **Confirmed**：`array/array.sql:13` 的 `save_query_result` 是一例；[当前分支](../crates/kernel/src/sql.rs)对该路径只接纳会话 `autocommit`。MO 的 `pkg/frontend/variables.go`、`query_result.go` 可查该变量定义及使用。不同变量的作用域和实际行为不同，不能用无操作赋值掩盖差异。 |
| 语句形状拒绝、语句分派拒绝、表达式拒绝、表引用拒绝 | 35 / 26 / 23 / 18 | **Confirmed**：分别对应 [sql.rs](../crates/kernel/src/sql.rs) 的规范 AST 比较和语句分派、[bind.rs](../crates/kernel/src/bind.rs) 与 [expr.rs](../crates/kernel/src/expr.rs) 的表达式分派，以及 [sql.rs](../crates/kernel/src/sql.rs) 的表引用限制。代表文件为 `cte/cte.sql:28`、`ddl/create_index.sql:7`、`expression/case_when.sql:6`、`dml/select/select_issue7858.sql:8`；这些通用分支包含不同 SQL 能力，需先按实际语义拆分。 |
| 显式事务条件下 DDL 被拒绝 | 13 | **Confirmed**：[engine.rs](../crates/kernel/src/engine.rs) 在已有事务且 `autocommit` 为真时拒绝 DDL；`optimistic/autocommit.test:13` 为一例。后续须先对照 MO 原语义与事务生命周期，不能仅删除保护。 |
| `system.statement_info` / `mo_catalog.mo_user_defined_function` 不存在 | 11 / 7 | **Confirmed** 为首差现象；MO 参考分别为 `pkg/bootstrap/versions/v4_0_0/cluster_upgrade_list.go` 和 `pkg/sql/plan/build_show.go`。当前 [relation_catalog.rs](../crates/kernel/src/engine/relation_catalog.rs) 可见的内置目录投影仅含部分目录。**Unverified**：各文件中缺失是实现缺口、夹具/前置依赖，还是两者共同造成，须沿实际初始化和查询路径核实。 |

其余首差按明确匹配规则标为：159 份类型拒绝、75 份其他不支持信息、44 份其他错误、27 份关系不存在、95 份未分类差异。关系不存在可能是前置失败连锁。类型拒绝只保留证据，**本协作者不分析实施窄整数或列类型存储**；它们不进入上表的后续能力建议。所有标签都是首差现象，不足以判定每份文件的完整根因。

## 证据、复核和复现

- **基线**：本工作树的证据基线提交为 `7e1fef5c276b872c3db73c7a207f678ac180dce2`；所有 307 个领域/隔离/长时尝试记录的二进制 SHA-256 均为 `bcdaf8c9dbb36a495cc8ff8030cb10135bcb871e8dc276ad42c2c49b7f9e3153`，与该提交的变更记录所列测试二进制一致。这里没有重新构建二进制，二进制由源码可复现构建这一点 **Unverified**。
- **原输入**：MO HEAD `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`；1009 份 case 和各自 result 的文件名及内容哈希与冻结清单全部一致。72 个领域、234 次隔离及 1 次长时运行的 307 个范围输入哈希也全部一致。没有修改官方 case/result。
- **测试器**：源码版本 `309a0ca650e0c55e90292767fd61e4976818d66d`，类与依赖哈希、测试器补丁哈希均在机器总表中。测试器有一处已记录补丁：`RSMetaData.equals` 对空元数据和列数不等返回 false；不是未修改的测试器。开启元数据比较和上游已知问题忽略；Java 17、UTC 驱动时区，socket 超时 6000 ms。
- **隔离边界**：首轮按 72 个顶层领域分别使用新引擎和测试器；隔离复跑为每文件单独运行。因此这是一张不同隔离上下文的去重证据表，不是一次共享状态的 1009 文件连续运行。原始语句计数不得作为功能覆盖率。
- **源文件**：冻结副本位于 `/Users/fangyuan/.grok/logs/mo-rust-collab-evidence-20261112/{full-real,isolated,select-for-update-300}/`；逐次隔离首差只存在于主工作树只读目录 `target/mo-regression/<evidence>/first-mismatches.json`。已将 306 份领域/隔离摘要与该只读目录核对，并将这些记录和长时复跑的首差与原始错误日志核对；逐首差的来源及哈希写入总表。该目录若清理，现有总表仍保留行号、信号和指纹，但原始 SQL/期望/实际值的复核及完全重生成需要保留原始产物。

在本工作树重生成并比较总表，可运行：

```bash
PYTHONDONTWRITEBYTECODE=1 python3 scripts/cj_case_ledger.py \
  --evidence-root /Users/fangyuan/.grok/logs/mo-rust-collab-evidence-20261112 \
  --artifact-root /Users/fangyuan/code/matrixone-rs/.claude/worktrees/codex/rust-kernel/target/mo-regression \
  --mo-source /Users/fangyuan/code/matrixone \
  --output compatibility/results/2026-11-12-full-case-ledger-macos-arm64.json
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p test_cj_case_ledger.py -v
```

生成器要求文件、范围、版本与运行指纹一致，遇到重复文件、不一致计数或缺失证据会报错；不会运行 SQL 或写入主工作树。已用独立核对程序逐条核验 1009 份历史、选中结果和分类，重生成结果逐字节一致。定向单测 7 项通过；遵照本协作者资源限制，没有重跑原 case 或完整 `make check`。

## 交给主线串行集成

本协作者只交付 `docs/mo-case-ledger.md`、`compatibility/results/2026-11-12-full-case-ledger-macos-arm64.json`、`scripts/cj_case_ledger.py`、`scripts/test_cj_case_ledger.py` 和本分支的 `CHANGELOG.md`。不修改主线正在写的内核、网关或现有回归脚本；部分后续调查涉及 `bind.rs` 和 `engine.rs`，由主线拥有并在当前轮完成后决定。

当前轮结束后，由主线核对本分支包含本文件的提交及上述文件清单，串行接收总表和说明，并按主线最新 `CHANGELOG.md` 人工合并变更记录，避免覆盖正在进行的工作。总表只对应 `7e1fef5` 和上述二进制，不应直接当作后续代码版本的验收。主线应先守护上列 19 个文件的已比较范围，再针对 11 个预备/清理错误、2 个无比较文件和 23 个异常文件安排受资源约束的原 case 复验，最后由主线执行所需的全量守护回归；忽略项始终单列。
