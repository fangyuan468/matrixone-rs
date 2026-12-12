# MO 全功能缺口账本

2026-12-12：local-dev 的现役 MOI 在两个独立空库均于第一张系统表建表失败，原版 MO 4.2.8 创建 226 张表。见[复现、对照与官方回放逐文件清单](../compatibility/results/2026-12-12-moi-bootstrap/README.md)及[Codex 修复任务](plan/moi-parity-repair-prompt.md)。

## 2026-12-10 全能力对齐第一批

冻结候选 `578cc73ba5ad256fc29afe32b12bf6fe4cd28594`；固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`、tester `309a0ca650e0c55e90292767fd61e4976818d66d`。本机证据在 `target/mo-regression/`：套件 `alignment-9UgX0W3f-suite`，候选 SHA-256 `44a57c71ee140d6d5cbe55ab7d1ba30af39545b7de8b6f38ad69c06e487369c0`。每个领域使用独立空库，`REPEATABLE-READ`，严格列元数据比较，领域预算 90 秒，客户端读取超时 6 秒；定向复跑沿用同一二进制及客户端设置，单文件预算 180 秒。

套件退出 1；72 个领域均有编排记录，1,009 份文件均在清单中。实际完成 59,683 条比对，41,999 匹配、17,684 差异；另有 1,078 忽略及 29,931 异常计数。文件状态为 190 通过、511 失败、7 上游忽略、230 异常、71 无执行覆盖记录。`dml`、`optimizer` 的领域进程超时且未落盘汇总，其中一些文件已在 `tester.log` 留下完成记录；`metadata` 被清理错误阻塞。完整覆盖状态和各文件证据分别见套件 `files.json`、`domains.json` 和 `first-mismatches.json`。这些计数描述回放，能力覆盖须按对外契约另验。

组合候选 `7aed8d448a0e842227088af12c4b919c17d8f59006680f338274df18180e4fc0` 的[固定输入回放与真实客户端证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md)已登记。套件 `publication-suite` 退出 1：72 个领域、1,009 份文件，45,016 条实际比较中 31,270 匹配、13,746 差异。目录 34/34；`dml`、`function`、`optimizer` 达到领域时间预算，301 份文件缺套件内执行覆盖。分别保留套件和同二进制定向报告。

下表的回放标签均以 `alignment-9UgX0W3f-` 开头。身份为隔离空库的系统管理员测试用户，除原文件显式创建的其他连接外。

| 能力或阻塞 | 原文件与首差 | 负责模块、状态和下一条验收 |
| --- | --- | --- |
| 系统库保护和测试库生命周期 | `metadata/information_schema.sql` 2 项和 `information_schema_statistics.sql` 32 项均匹配；`metadata` 回放仅在测试器的 `DROP DATABASE IF EXISTS information_schema` 处被拒绝，对照 `metadata-statistics` 退出 0。固定 MO `authenticate.go` 中 `DropDatabase` 的直接写标记和 `authenticate2.go::verifyLightPrivilege` 拒绝真实客户端改系统库；`zz_accesscontrol/inner_object.result:154` 也期望拒绝。 | 固定 MO `sys:root:moadmin` 与候选的 bootstrap 连接均返回 20101/HY000（`reference-probe`）。修复 tester 自动清理复用内置库清单；候选 `metadata-cleanup-fixed` 和固定 MO `fixed-mo-metadata-after` 均 34/34 严格通过。固定 MO 用原 tester 的 `fixed-mo-metadata-before` 同样被清理拒绝阻塞。自检覆盖大小写和普通库仍执行 DROP；`cleanup-authz-guard` 原文件主动 DROP 系统库的拒绝断言仍通过，该文件另有 28 项差异、16 项忽略。 |
| 列存表的 `mo_ctl FLUSH` 名称解析 | 固定 MO `pkg/sql/plan/function/ctl/cmd_flush.go:48–81` 按表 ID 或库、表及可选账号解析目标。`reference-probe/flush-column-mo` 中系统管理员两种按名输入均成功，普通账号被拒绝。`*-column-flush-before-*` 四份原文件和 `reference-probe/flush-column-before` 复现按名访问列目录时报 1235；按 ID 继续成功。 | Rust 管理命令与列目录，名称解析和本地提交屏障子范围 `Verified`。冻结 `df8a727d…` 已通过完整门禁，真实客户端验证短名、账号后缀、ID、普通租户拒绝和事务回滚；11 条原 SQL 严格匹配，5 条只剩列精度差异，4 条因上游 DATA BRANCH 缺表。见[逐行审计](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#列存-flush-按名解析)。物理封块、磁盘清理和跨节点控制单独验收。 |
| `mo_ctl` 的 wire 列定义 | 固定 MO 真实客户端 `reference-probe/set-subquery-mo/control-metadata.stdout`：FLUSH 与 CHECKPOINT 为 `VAR_STRING`、字符集 33、列长 4294967295；冻结 mors 的 CHECKPOINT 为 `BLOB`、字符集 46、列长 0。`diff_10.sql`、向量 NULL entries 用例期望 JDBC 精度 -1；`diff_7.sql`、`clone_appendable_obj.sql` 中的旧预期为 0。 | Rust 控制命令结果定义与 Go wire 映射，`Gap`。按固定 MO 实测统一核对文本和预处理；原文件间的预期差异分别保留，不修改测试器或结果。 |
| 会话空闲超时 | 固定 MO `pkg/frontend/server.go:661–733` 在每个命令读取前应用 `wait_timeout`，握手按 `CLIENT_INTERACTIVE` 取 `interactive_timeout`。`reference-probe/idle-timeout` 中默认 86400 秒的 MO 连接空闲 33 秒后可用，设置 `wait_timeout=2` 后空闲 3 秒断开；冻结 mors 默认 30 秒断开，拒绝会话设置，仍可执行下一语句。`function/func_mo.sql` 在域内回放出现连接已空闲 44.306 秒的清理错误，同 SHA 单文件无基础设施错误。 | Go 连接生命周期及 Rust 会话变量。`bb63ed11…` 的会话赋值、两变量读取、空闲断开、交互位、执行及收包期限边界为 `Verified`。两份原变量文件的会话断言通过，原函数域的清理断连消失；完整门禁和[客户端差分](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#mysql-会话空闲时限)已核对。全局持久设置、部署自定义上限、通用变量查询／赋值、二进制 PREPARE 诊断文本及 `net_write_timeout` 仍为 `Gap`。 |
| SET 用户变量的标量子查询 | 固定 MO `pkg/frontend/mysql_cmd_executor.go::doSetVar` 逐项求值更新；`reference-probe/set-subquery-mo` 验证单值、空集、多行报错、取多列结果首列和上一项变量可见。冻结 mors 的 `set-subquery-before` 对七条 SET 中子查询均返回 1235。`sequence/seq_func2.sql` 和两个 IVFFLAT 原文件有直接覆盖。 | Rust 会话变量求值和授权查询，`Gap`。复用查询的事务视图、鉴权、取消和预算。多列子查询取首列、后续项失败前序赋值保留，以及 MO 实测 SET 后回滚仍保留本事务写入，分别跟踪语义和安全边界。 |
| `mo_ctl` 磁盘清理控制 | `dml/checkpoint/checkpoint.test:48,50` 预期 DiskCleaner `stop_gc` 与 `start_gc` 成功，`dml-first` 返回命令不支持；30 匹配、2 差异、2 忽略。固定 MO `cmd_disk_cleaner.go:27–114`、`handle_debug.go:741–770`、`controller.go:483–548,576–598` 路由到删除回收定时任务、取消并排空已运行任务，以及重新调度回收。`reference-probe/disk-cleaner-contract` 实测重复停止成功，重复启动返回 20101/HY000 `duplicate job`，普通用户返回权限错误，CN 目标返回 20105/HY000。 | Rust 管理命令与后台列对象回收，`Gap`。MO 控制器日志证实停启进入实际管理路径；下一步用可回收对象证明停用期间保留、恢复后回收，覆盖运行中回收与快照保护。 |
| JOIN 驱动多表 DELETE | `dml/delete/delete.test:13` 的跨库 `DELETE ... USING ... JOIN` 被明确拒绝；`dml/delete/delete_multiple_table.sql:34` 的单目标 `DELETE t1 FROM t1 LEFT JOIN ...` 也被拒绝。分别见 `dml-stalled`、`dml-delete-multiple`。固定 MO `build_delete.go::buildDelete` 绑定目标，复用 `deleteToSelect` 生成待删行。 | Rust DML、JOIN 与事务写入，`Gap`。共享多表 UPDATE 的行键投影并把各物理表的删除送进同一外键和索引写入批次。定向内核覆盖双连接、索引、逐表授权和外键；官方回放与真实客户端证据见下。 |
| 大批量自读取 INSERT 与后续 COUNT | `dml-stalled` 约 99 秒完成，273 匹配、45 差异、22 忽略、8 异常。`delete.test:190,195` 的 `INSERT ... SELECT * FROM t` 触发 6 秒限制，之后第 192、197、199 行 COUNT 都返回 524,224，期望 8,387,584。JOIN 删除拒绝和大批量路径分别跟踪。 | Rust INSERT SELECT、事务写入及取消。客户端超时及下游行数差已复现；`reference-probe/large-insert-timed` 中 262,144→524,288 行耗时 9.635 秒，下一次翻倍耗时 25.190 秒；131,072 行的显式事务翻倍后回滚恢复到 131,072。优先定位来源物化、目标写入与 COUNT 三阶段的成本，保持写入边界及取消语义。 |
| 优化器统计表函数、聚簇键与领域计时 | `optimizer/associative.sql:34` 的 `table_stats(..., 'patch', ...)` 返回表函数未实现；`optimizer/blockfilter.test:6` 的多列 `CLUSTER BY` 定义发生语法错误。`optimizer-first` 17 条比对，`optimizer-slow` 约 34 秒；领域前五份已执行，`optimizer-stalled` 的 `group.test` 单文件约 35 秒完成。 | Rust 表函数、DDL 和查询规划，各为独立 `Gap`；基线有累积耗时与报告丢失。分别比较统计的读写与重置、聚簇键定义和可观察的数据/计划行为；超时单列。 |
| `MAX` 未定型 `NULL` 的返回类型 | `function/func_aggr_max.test:2` 双方值均为 NULL，期望 JDBC `TINYINT` 宽度 8，候选给 `VARCHAR`。`function-timeout` 单独运行完成 213 匹配、13 差异、2 忽略，无 `synccommit` 基础设施错误。固定 MO `list_agg.go` 与 `type_check.go::fixedUnaryAggTypeCheck` 为极值聚合的未定型 NULL 选择第一个支持类型 `uint8`。 | Rust 聚合绑定与客户端元数据，`Gap`。对照 `MAX(NULL)`、`MIN(NULL)`、显式类型的 NULL、全 NULL 的列及 PREPARE 元数据；大 DECIMAL 的失败独立验证。 |
| 单表 `DELETE … ORDER BY … LIMIT` | `dml/delete/delete.test:99–100` 在组合候选报 1235；固定 MO `build_constraint_util.go:888–954` 把 WHERE、ORDER BY 和 LIMIT 传给同一删除选行计划。`reference-probe/delete-order-edge` 复现多键、NULL 顺序、参数、临时表和 LIMIT 0 校验。 | Rust 选行与原子写入。`ordered-target-delete` 第 99–100 行和真实客户端基本用例通过，已验证可见列、有界排序、预处理和回滚子范围。隐藏行标识序号仍为 `Gap`；原文件首差移至第 125 行的列存非主键自增。 |
| 列存非主键与多个 `AUTO_INCREMENT` 列 | `dml/delete/delete.test:125`、`auto_increment/auto_increment.sql:27`、`auto_increment/auto_increment_columns.sql:133` 均命中同一列存建表拒绝。固定 MO 客户端探针覆盖独立计数、显式高值、UPDATE、回滚、二级索引和 TRUNCATE。 | Rust 表定义、自治序列、并发写入与恢复。已验证逐列序列、唯一约束、快照数据和索引、重开，修后 `auto_increment.sql` 321/321、`update.test` 168/168。`LAST_INSERT_ID()`、快照恢复后序列分配块、重复键诊断及越界诊断仍为 `Gap`。DELETE 首差移到第 184 行批量自读取 INSERT。 |
| 索引定义与命名快照 | `snapshot/nonsys_create_snapshot_without_account.sql:618,644` 先加索引，再创建账户快照；`reference-probe/index-ddl-snapshot-before` 用合成表复现同一引擎停止。固定 MO `pkg/sql/compile/ddl.go` 的 ADD INDEX 处理与真实客户端 `index-ddl-snapshot-mo` 均支持该序列。 | Rust 二级索引 DDL、列目录与命名快照。ADD KEY 路由到 CREATE INDEX，回填索引并更新 SQL 目录；物理列目录保留创建时的索引副本。修复将 SQL 成员中事务可见的二级索引定义与物理代次分别冻结：索引增删后的快照与恢复子范围为 `Verified`：真实客户端与固定 MO 一致，三份原文件均通过 `sp16` 断言，四级恢复强杀通过。历史目录、集群表等剩余差异见[原文件结果](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#索引-ddl-后的命名快照)。 |
| 快照历史系统目录 | 两份非系统账号快照文件的第 48–51 行要求历史读取 `mo_tables`、`mo_database`、`mo_columns`。固定 MO `pkg/frontend/snapshot.go:1760–1798` 把历史时间点、租户和快照范围交给绑定器。`reference-probe/historical-catalog-mo` 显示账号、库、表三级快照都能读到快照时同租户其他库的目录；删表、删库和改列后仍读取旧定义，另一租户不可读取该快照。 | Rust 历史绑定和虚拟目录，`Gap`。`historical-catalog-before` 中账号快照读目录报 1146，表/库级报 1235，跨租户拒绝保留。当前 v88 表/库快照只保存目标库的成员，无法从现有成员恢复其他库的历史目录，也不能从实时目录补齐。完整方案需要冻结同租户历史目录元数据，和表数据的恢复范围分开；持久元数据方案及兼容策略须单独确认。 |
| 暂存事务的主键与二级索引校验顺序 | `optimistic/atomicity_1.sql:124` 的第二次同主键写入曾触发 `unexpected secondary index entry`；`reference-probe/index-duplicate-before-recheck` 用两个索引的合成表复现引擎停止和事务未提交。 | Rust 暂存列写。先解析主键身份，再检查普通索引完整性；重复键仅拒绝该语句，事务、引擎与重开保持可用，此子范围为 `Verified`。原文件第 125 行提交及清理恢复，第 124、126 行仍有乐观语义差异：固定 MO Optimistic/SI 提交同主键两行，默认悲观模式保留首行并返回 1062/HY000，mors 返回 1062/23000。乐观语义和 SQLSTATE 为 `Gap`。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#暂存事务中的重复主键)。 |
| 列存锁定读的过滤行集合 | 固定 MO `pkg/sql/plan/query_builder.go` 在 WHERE 后加入锁算子，`pkg/sql/colexec/lockop/lock_op.go::performLock` 按过滤后的主键加锁。`pessimistic_transaction/select_for_update.sql:115–127,166–169` 用两个会话验证未命中写入。固定 MO 的真客户端对照另覆盖等待后命中集合变化、空集合及事务自身写入。 | Rust 读已提交行锁，有界列存整数范围加过滤的子范围已通过定向测试和冻结真实客户端差分；[官例与完整门禁](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#锁定读的首个独立阻塞)分别验收。有界纯主键比较合取见下项；其余未覆盖形状仍为 `Gap`。 |
| 无显式主键列存表的锁定读与自提交 INSERT | 固定 MO `pkg/sql/plan/build_insert.go:329–334` 排除用户 INSERT 列中的隐藏主键；`select_for_update.sql:196–205` 验证持锁时另一连接可插入并读回。真实客户端修前连已有唯一键的 INSERT 也等待。 | Rust 隐藏行锁、意向锁与普通唯一索引锁。冻结 `113f0de9…` 的第 204–205 行严格匹配；真实客户端和重开验证无冲突 INSERT 及重复键拒绝，完整门禁另记。第 271、280 行在冻结 `58dfd308…` 上已严格匹配；无主键表的其他谓词与显式事务写入仍为 `Gap`；自提交 DELETE 单列。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#隐藏行锁与普通自提交-insert)。 |
| 列存整数 `IN` 锁定读 | `pessimistic_transaction/select_for_update.sql:350–358`；固定 MO 在有无二级索引时均允许不同主键的 INSERT 和未命中行 UPDATE，命中行的 UPDATE 和空结果时的 DDL 等待。 | 冻结 `d426e9f4…` 在无 NULL 有界整数列表上通过双连接、重开、原版第 357–358 行和两个守护文件。含 NULL 的返回行差异和其他形状仍是 `Gap`。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-与空结果-ddl)。 |
| 列存二级索引 `BETWEEN` 锁定读与并发写 | `pessimistic_transaction/select_for_update.sql:447–461`；固定 MO 允许锁定结果外的 INSERT 和显式事务 UPDATE，命中行的 `LIKE` UPDATE 等待。 | 冻结 `d8e6afaa…` 的有界整数 `BETWEEN` 锁定读和非主键暂存范围 UPDATE 通过真实客户端与原版第 451、461 行；命中行冲突、索引原子提交和重开均已验证。空二级范围的加列和 TRUNCATE 仍为 `Gap`。[双连接对照](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#后续二级索引-between-的对照)。 |
| 列存有界纯主键比较合取的锁定读 | 固定 MO `pkg/sql/plan/query_builder.go::collectLockTargets`、`pkg/sql/colexec/lockop/lock_op.go` 对实际命中行加锁。真实双连接确认边界、间隙和命中行的不同锁行为；固定原版缺这组三项并发断言。 | 冻结 `aaf5dfa7…` 通过三项 DML 差分，命中同行写入仍等待；三份原版逐条结果保留。独立 `DROP INDEX … ON` 在空结果下仍等待，为 `Gap`；保留 `ADD COLUMN` 与 `TRUNCATE TABLE` 等待语义。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界纯主键比较合取)。 |
| 无显式主键列存表的并发 DELETE | `pessimistic_transaction/select_for_update.sql:469–508`；固定 MO 对已锁行等待，对不同隐藏行的显式及自提交删除均可在放锁前完成。同值重复行按各自行身份删除；显式事务可读到自己的删除，另一连接仍读到原行，回滚恢复。 | Rust 隐藏行读锁、原生和暂存删除。冻结 `2603a33d…` 的有界自提交 DELETE 通过真实客户端、重开、原版第 503、504、507 行和完整 `make check`；冻结 `e4c172f7…` 的有界显式 DELETE 已通过真实三连接、保存点、重开和提交前后进程强杀，完整门禁被历史延迟 FIN 释放超时阻塞。其他无主键写入和复杂 DELETE 仍为 `Gap`。[显式 DELETE 证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键列存表的暂存-delete)。[三连接对照](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#无显式主键-delete-的独立对照)。 |
| 预处理 `IN` 删除与整数算术锁定读 | `pessimistic_transaction/select_for_update.sql:698,722`；固定 MO 允许不命中的整数列表删除及算术谓词不匹配的点写，实际命中行仍冲突。 | 冻结 `bd7def7b…` 的有界列存子范围已通过真实客户端、重开和原版两行及三个邻近断言。其他表达式形状及显式事务的 `IN` 删除仍沿用原分类。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界整数-in-删除与算术谓词锁定读)。 |
| `EXISTS` / `IN` 锁定读只锁实际命中的外表行 | `pessimistic_transaction/select_for_update.sql:898–926`；固定 MO `pkg/sql/plan/query_builder.go:3355–3376,5771–5816` 按 WHERE 改写后的左侧关系选择锁目标。 | 冻结 `907148b6…` 在两表各至多 256 行、简单正向谓词的范围通过真实客户端、重开、原版第 906、920 行及同冻结 `make check`。其他子查询形状仍为 `Gap`。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#有界子查询谓词锁定读)。 |
| CTE、派生表、视图 LIMIT 的锁定范围 | `pessimistic_transaction/select_for_update.sql:963–996`；固定 MO 对命中行锁定，排除 LIMIT 之外的行，普通 JOIN 两侧按参与结果的基表行锁定。 | 冻结 `26102319…` 的有界列存子范围为 `Verified`：真实 MySQL 客户端 34 项与固定 MO 一致，原版第 969、994 行及两条读回新增匹配。顶层正数 LIMIT 保留截断前的行锁，LIMIT 0 不取行锁。超预算、聚合、DISTINCT、表达式子查询等继续按原分类；直接 JOIN 持久视图仍为 `Gap`。[逐项证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#limit-视图派生表和-cte-的锁定读)。 |
| 递归 CTE 的锁定读诊断与普通读 | 固定 MO `pkg/sql/plan/query_builder.go:2647–2665,4597–4660`；`pessimistic_transaction/select_for_update.sql:984`。 | 冻结 `302b91bd…` 在直接引用、单声明及单递归成员的形状返回 `20105/HY000`，真实客户端与官方断言通过。递归查询执行及其余形状仍为 `Gap`。[证据](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#递归-cte-锁定读诊断)。 |
| KEY 分区表、目录和重开 | 原版 `pessimistic_transaction/select_for_update.sql:542`；固定 MO 支持建表、分区目录、普通字段更新、回滚与重开，主键改变诊断需独立确认。 | 冻结 `2603a33d…` 建表报 1064；`Gap`。涉及持久目录及格式，待确认后接入解析、分区身份与路由生命周期。[真实客户端](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#key-分区表的持久目录与回滚边界)。 |
| `COM_SET_OPTION` | 固定 MO `pkg/frontend/mysql_cmd_executor.go:3736–3741,4273–4292`：选项 1 清除连接多语句标志，其他请求保留原值，所有请求返回 OK。 | Go 命令分派。`86ad0e95…` 的命令确认和标志行为 `Verified`。两种握手请求下 12 帧和 6 次 C 客户端选项调用成功，后续 PING 及单语句可用；OK 包扩展字段仍有差异。[对照](../compatibility/results/2026-12-10-mo-alignment-first-batch-macos-arm64.md#com_set_option-命令)。 |
| `COM_FIELD_LIST` 与列目录 | 固定 MO `pkg/frontend/mysql_cmd_executor.go:3625–3634` 接收字段清单入口；标准 C 客户端在固定 MO 得到 2008/HY000，组合候选明确拒绝 1235/0A000。`mysqlshow` 在两端成功，MO 多出 Collation、Privileges 列。 | Go 协议和 Rust 目录。`COM_FIELD_LIST` 可正常返回字段定义的契约为 `Unverified`，诊断和列目录差异为 `Gap`；下一步分别核对包级证据和官方目录授权。 |
| 停用的函数样例与孤立结果 | `function/udf.sql` 只有注释及空行，`function-empty` 零比对；同名历史结果文件仍在。套件另列只有结果文件的 `function/func_args_length.result`。 | 官方输入覆盖空白，`Unverified`。保留原文件，另用固定 MO 对照各 UDF 公开类型与执行权限；按实际函数签名补证据。 |

71 份缺执行覆盖记录的文件均已单独回放（已有标签加 `missing-001` 至 `missing-064`）：10 通过、60 失败、1 阻塞（`function/udf.sql` 零比对）。`isolate/records.json` 记录全部 254 份异常文件的独立回放：27 通过、227 失败，0 超时及漏报；其中 59 份仍有不完整执行、9 份有基础设施错误、224 份有比较差异（分类可重叠）。这些补充结果和套件原报告独立保留。`fixture-dump` 用原文件要求的合成身份回放 `optimistic/transaction_enhance.sql`，异常从 202 降至 1，剩余 64 项失败，首差为事务内列生命周期 DDL 拒绝。`fixture-root` 回放 `tenant/privilege/alter_user_password.sql` 为 65 匹配、5 差异，首差为未实现的 `ALTER USER` 选项。协议、权限、并发事务、恢复、工具、运维、集群和官方 SQL 未覆盖的契约继续按[对齐计划](plan/mo-capability-alignment.md#3-能力清单谁负责什么算覆盖)逐项取证。云或闭源行为在能取得对应契约与可用环境前保持 `Unverified`。

固定 MO 多表删除的参考锚点：`pkg/sql/plan/build_delete.go:25–96` 绑定目标并建立逐表删除计划，`build_constraint_util.go:888–954` 从原 JOIN/WHERE 投影，`build_dml_util.go:2822` 执行写前投影/去重，`pkg/frontend/authenticate.go:6559–6602` 对物理目标要求 DELETE、其他来源要求 SELECT。`reference-probe/delete-join-cte` 表明，单目标带 JOIN 而没有 `WHERE` 时，固定 MO 的 SELECT 只匹配键 1，DELETE 却删除键 1 和 3；CTE 与普通派生源均复现。`build_delete.go:69` 的清空表准入只检查目标数量、WHERE 和 LIMIT。`reference-probe/delete-join-truncate-control` 确认 `delete_opt_to_truncate` 默认启用，关闭后相同 CTE DELETE 保留未匹配的键 3，显式 `WHERE` 的 `USING` 形式在默认开关下也保留键 3。候选按 JOIN 匹配行删除；默认开关的差异单列为 `Gap`。`reference-probe/delete-join-contract` 记录 RESTRICT 拒绝后两张表保持原状；固定 MO 返回 20101/HY000，候选沿用外键 1451/23000。诊断与事务完整对齐均保留 `Gap`。

列存 CTE 候选 `af0591c90812555e661fb01f6bb31ac9cfa594c0a3c1bda8182facfd20a1d11a` 的 `column-cte-*` 回放（匹配／差异／官方忽略／异常）：`delete_multiple_table.sql` **89/0/2/0**、`delete.test` **289/28/22/9**、`func_aggr_min.test` **54/10/7/0**、`func_aggr_max.test` **214/12/2/0**、`metadata` **34/0/0/0**、`update.test` **159/9/17/0**。多表 DELETE 对照原基线消除 35 处差异；`delete.test` 第 46–47 行 CTE 写和后续查询通过，首差移至第 99 行 `DELETE … ORDER BY … LIMIT`，第 196 行新增超时相关差异。UPDATE 守护新增第 33–34 行 CTE 通过。真实客户端对照 `reference-probe/delete-join-column-final` 覆盖两种删除语法、预处理的回滚、外连接、同表别名和级联的 3 行影响计数；MIN/MAX 的类型、长度、标度及 `UNSIGNED`/`NUM` 匹配，mors 仍额外设置 `BINARY`。

`reference-probe/large-insert-cancel-phase` 中，冻结基线在约 1 秒断连后保持 262,144 行，约 6 秒断连后为 524,288 行。后者的同进程采样仍在 `commit_sql_write → Publisher::prepare_columns_many → apply_sql_column_rows`，即原生持久提交前的可逆逐行写入。确定性测试在写入第一行后注入取消：修前返回成功且 2 行受影响；改用自动提交语句的取消标记检查每行及回调结束边界后，返回 1317/70100，数据与二级索引保持，重试和重开得到预期值。显式 COMMIT、成对提交的已接管阶段和已进入原生持久提交的结果分类沿用原契约。大批量性能仍为独立 `Gap`。

**2026-12-03 W3A 施工状态：** ADR 0181 的 staged 私有工作区、事务工作区 32 MiB 硬上限和原子发布已接线，13 项定向验收通过，行锁回归两项旧语义断言失败，交付版本及完整指定回归尚待验证；实例级双层预算及三处进程强杀留待切片 2。

**2026-12-02 W3A 未完成：** SQL 服务已分离隔离级别显示与 RC 执行，但显式事务仍跨语句持有原生写资源。事务私有工作区、覆盖所有写形态的锁后重验、事务/实例写集预算及对应强杀恢复均待实现和验收。逻辑锁等待图已接入 holder 与 FIFO 边，锁定读的双事务死锁回滚有局部测试；写写死锁验收仍返回 1205。READ ONLY 访问模式及超时默认值候选见 [ADR 0154](adr/0154-transaction-access-mode.md) 和 [ADR 0181](adr/0181-single-node-pessimistic-rc.md)，不代表并发写已对齐。

Confirmed（读已提交语句快照与单写者等待，`b146818e…`）：固定 MO 的 RC 每语句快照推进和锁等待后重读已改编到 ADR 0124 的 redb 两态事务。RC 在每条命令刷新未升级快照，首次持久写等待活跃写者并响应取消与超时；SI 保留稳定快照和 20619。`SET TRANSACTION` 按 MO 只接受语法，实际隔离由显式服务配置或会话变量控制。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

同一最终候选回放五份未改官方原文件：悲观 FLUSH **35 成功/0 失败/0 官方忽略/0 异常/0 未执行**，悲观 WW conflict **59/0/0/0/0**，SET TRANSACTION **4/0/0/0/0**，乐观 FLUSH **35/0/0/0/0**，事务 PREPARE **101/0/0/0/0**，五份均严格完整通过且开启元数据比较，无解析或基础设施诊断，结果不加总。[逐文件证据与审计](mo-regression.md#2026-11-16-读已提交语句快照与单写者等待)。

本块接受 `read_committed_statement_refresh_subscope_accepted=true`、`read_committed_single_writer_wait_subscope_accepted=true`、`set_transaction_frontend_noop_subscope_accepted=true`，`selected_official_files_accepted=true` 仅限这五份文件。`multi_writer_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_deadlock_detection_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。自动提交及内部权限写仍立即冲突；行/表/范围锁、锁 owner 图、死锁检测、持久事务 ID、多写者语句合并、分布式事务、完整协议和真实持久恢复仍是缺口。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有序多操作 ALTER 的统一 Schema／行键／索引／视图重塑，`23871f24…`）：固定 MO `buildAlterTableCopy` 的顺序 `CopyTableDef` 改写已改编到现有 Rust 行式事务。`ADD/DROP/RENAME COLUMN` 与 `ADD/DROP PRIMARY KEY` 先形成最终 Schema、行键、二级索引和多层通配视图写集，再做首次 redb 修改；后段语义失败不会留下前序变更。纯 RENAME 不扫描行，DROP/PRIMARY 复用两阶段索引重塑。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

同一最终候选回放四份未改官方原文件：Add/Drop Column **312 成功/154 失败/6 官方忽略/0 异常/0 未执行**，Primary **239/26/0/0/0**，Rename **184/85/0/0/0**，`ddl/index_metadata.sql` **89/0/0/0/0** 严格完整通过。Add/Drop 新增成功 4、丢失成功 0；Primary/Rename 成功日志逐字不变，Index 成功及空错误日志逐字不变。四份均开启元数据比较且无解析或基础设施诊断，结果不加总。[逐文件证据与审计](mo-regression.md#2026-11-16-有序多操作-alter-的统一-schema行键索引视图重塑)。

本块接受 `ordered_multi_operation_alter_subscope_accepted=true`、`final_schema_row_key_and_secondary_index_reshape_subscope_accepted=true`、`ordered_wildcard_view_reshape_subscope_accepted=true`、`late_validation_explicit_transaction_atomicity_subscope_accepted=true`。只有 Index 官方文件严格完整通过，三份 ALTER 文件及合范围未验收：`selected_official_files_accepted=false`、`multi_operation_alter_support=false`、`full_alter_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。

MODIFY/CHANGE、RENAME TABLE、多操作索引、外键、分区、自增类型转换、大语句、在线 DDL、事务隔离与锁、协议和真实持久恢复仍是缺口。最终 `make check` 仅在三项既有 Clippy 诊断处 exit 2，后续 workspace/Go 全量步骤未执行；三个既有非 ALTER 测试断言差异保留，未记为通过。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（标量数学共同重载与精确 DECIMAL 取整，`406e06eb…`）：固定 MO 的函数重载、`generalMathMulti` 常量刻度、整数/浮点/DECIMAL 算法和诊断已接入 `scalar_math.rs`、`decimal.rs` 及现有表达式 owner。SIN/COS/TAN/COT/ASIN/ACOS/ATAN/ATAN2、SINH/EXP、LN/LOG/LOG2/LOG10、DEGREES/RADIANS/PI/SIGN/POWER、SQRT 与 ROUND/CEIL/FLOOR/TRUNCATE 共用类型检查、定义域和溢出策略；动态或 NULL 刻度按 MO 拒绝。CEIL/FLOOR 的文本直接采用 ParseFloat 语义，精确 DECIMAL 不经过浮点中间值。无新增依赖、ABI、wire、spill 或格式变化，最大格式 v67，ABI 14，feature bits 31。

同一最终候选串行执行 19 份 `func_math_*` 和两份 DECIMAL 官方原文件：17 份零忽略严格完整通过，ABS 与 ROUND 含官方忽略通过；FLOOR 为 **81 成功/14 失败/0 官方忽略/0 异常/0 未执行**，DECIMAL 为 **518/64/8/0/0**。全部 21 份均无未报告、解析或基础设施诊断，结果不加总；相对本块首轮候选新增成功 13 条、丢失成功 0 条。[逐文件证据与审计](mo-regression.md#2026-11-16-标量数学共同重载与精确-decimal-取整)。

本块接受 `scalar_math_common_overload_subscope_accepted=true`、`scalar_math_domain_and_overflow_subscope_accepted=true`、`constant_math_scale_validation_subscope_accepted=true`、`decimal_scaled_exact_rounding_subscope_accepted=true`、`scalar_math_text_parse_float_subscope_accepted=true`。17 份对应文件的严格验收为 true，ABS/ROUND 仅含官方忽略通过；FLOOR、DECIMAL 和 21 文件合范围未验收，`selected_official_files_accepted=false`、`full_expression_evaluation_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。

FLOOR 余下 13 条空来源 INSERT 的缺列默认值诊断及 1 条 DECIMAL→DATE 转换属于独立 owner；DECIMAL 仍有普通裸字面量、UINT/hex 赋值、科学计数比较、UNSIGNED DDL、DELETE LIMIT、CAST、聚合、EXPLAIN 和元数据缺口。完整 SQL mode、无符号 DIV、事务、协议、持久恢复及其他数学表达式组合未由本块关闭。未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（单机 mo_ctl 持久化控制屏障，`21abb907…`）：FLUSH、CHECKPOINT、GLOBALCHECKPOINT 已接入现有 SYNCCOMMIT owner。FLUSH 在调用者事务 View 解析表 ID 或 `db.table[.account]`，三类命令随后验证 fresh committed redb read snapshot；现有 Immediate 写入提供本地持久化基础，不伪造 TN/S3 flush、checkpoint manifest 或跨节点状态。MO 形状 JSON、自动列名、duration 参数、PREPARE metadata 和跨账号目标有窄测；SIGKILL 后重开已验证已提交行。格式保持 v67，ABI 14，feature bits 31。

同一最终候选回放六份未改官方原文件：`optimistic/flush.test` **34 成功/1 失败/0 官方忽略/0 异常/0 未执行**，`pessimistic_transaction/flush.test` **33/2/0/0/0**，`subquery/subquery-with-in.sql` **714/0/21/0/0**（含官方忽略通过），`dml/checkpoint/checkpoint.test` **26/6/2/0/0**，`dml/replace/replace.test` **104/80/0/0/0**，`array/array.sql` **182/18/0/0/0**。六份均 0 基础设施及解析诊断，不加总；IN 相对上一交付仅新增第 1186 行 FLUSH，旧成功全部保留。

本块只接受 `mo_ctl_flush_committed_barrier_subscope_accepted=true`、`mo_ctl_checkpoint_committed_barrier_subscope_accepted=true`、`mo_ctl_globalcheckpoint_committed_barrier_subscope_accepted=true`、`mo_ctl_relation_id_and_account_target_subscope_accepted=true`、`mo_ctl_prepare_metadata_subscope_accepted=true`。`selected_official_files_accepted=false`、`full_mo_ctl_support=false`、`full_mo_ctl_flush_support=false`、`full_checkpoint_support=false`、`full_transaction_isolation_and_lock_support=false`、`full_wire_metadata_verified=false`、`full_persistent_recovery_verified=false`。专用 FLUSH 文件仍有单 writer 并发 INSERT 及级联，CHECKPOINT 仍有 snapshot/DiskCleaner，REPLACE 和数组仍有其他能力失败；真实 TN/S3 屏障、跨节点控制、完整事务与持久恢复仍是缺口。进程强杀已测，真实断电、满盘和跨格式恢复未测。`make check` 在未改代码的三处既有 Clippy 告警处 exit 2；未跑 1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐文件证据与审计](mo-regression.md#2026-11-16-单机-mo_ctl-flush--checkpoint--globalcheckpoint-持久化控制屏障)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（IN 子查询括号集合形状与共同绑定诊断，`31d40397…`）：固定 MO 的括号 UNION 操作数、标量 IN 多列诊断及无表通配诊断已接入现有 Rust 解析和绑定路径。`sql.rs` 将该 IN 形状交给既有 `parse_query`，并把多层括号 IN 归一前移到解析出口；`bind.rs`、`query.rs`、`views.rs` 和防御性执行分支共用诊断。行值 IN 宽度、UNION 执行、MARK/NULL、OuterScope 与预算未改，无新增依赖、执行器、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `subquery/subquery-with-in.sql`：**713 成功/1 失败/21 官方忽略/0 异常/0 未执行**，相对 `6b2c7a94…` 仅第 **10、11、33、34、553** 行新增成功，丢失成功 0、新增失败 0；第 **1186** 行 `mo_ctl FLUSH` 仍是唯一失败。`predicate_subqueries` 为 **21 通过、3 个既有失败**，`relation_catalog` 7/7、lib `sql::` 2/2 通过。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、106094 行。

本块只接受 `parenthesized_union_in_subquery_shape_subscope_accepted=true`、`scalar_in_subquery_width_diagnostic_subscope_accepted=true`、`no_table_wildcard_diagnostic_subscope_accepted=true`。`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_subquery_support=false`、`full_wire_metadata_verified=false`、`mo_ctl_flush_support=false`；完整 IN/UNION 语法、通用诊断、真实 FLUSH、完整目录、索引大语句与 spill、事务隔离与锁、协议和持久恢复仍是缺口。既有索引/JOIN/CTAS/IN/UNION 子范围未改。JOIN/rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-in-子查询括号集合形状与共同绑定诊断)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（非唯一二级索引两阶段校验与分批维护，`886007ce…`）：固定 MO 的逐批二级索引投影、主表/索引删除后插入和有界写缓冲已改编到现有 Rust 行式写路径。`indexes.rs` 对超过原条数或编码字节预算的纯非唯一索引语句重新执行完整两阶段校验，`write.rs` 按索引和 4096 个行变更分块应用，每块最多 8192 条增删项，批路径在旧行仍在时先维护索引再写行。小语句和唯一索引保持原全量增量集、预算和写序；DDL reshape/backfill 不改。Rust 没有 MO 向量批、隐藏索引表或 S3 writer，本块不提供 spill、通用流式 DML 或完整索引写路径，最大格式 v66。

同一最终候选回放未改 `subquery/subquery-with-in.sql`：**708 成功/6 失败/21 官方忽略**，相对 `0d20a6c2…` 仅第 1123、1124 行新增成功，丢失成功 0、新增失败 0，剩余第 10、11、33、34、553、1186 行；`join/join.sql` **180/0/0**，成功及失败日志逐字一致。两份均 0 异常、0 未执行，不加总。核心 Rust 守护 **39 通过/0 失败/0 忽略**，lib 故障/强杀矩阵 1/1；`predicate_subqueries` 另有 19 通过及 3 个既有失败。make build、定向 Clippy、fmt、inventory 和 diff check 通过，inventory 为 408 个代码文件、105905 行。

本块只接受 `bounded_nonunique_secondary_index_batch_maintenance_subscope_accepted=true`。`full_secondary_index_maintenance_support=false`、`secondary_index_spill_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`；既有 JOIN、CTAS、mo_indexes、数值赋值及 IN/UNION/REAL 子范围保持。完整二级索引批量维护、唯一索引大语句、DDL 大语句、spill、事务隔离与锁、协议和完整持久恢复仍是缺口。第 1124 行旧式类型标记差随级联失败消失，不证明完整 wire 元数据一致。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-非唯一二级索引两阶段校验与分批维护)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（INNER JOIN 有界 Build/Probe 侧选择与配对发射次序，`4caaddeb…`）：固定 MO `determineBuildAndProbeSide` 的加权侧选择及 hashjoin 的 Probe/Build 配对发射次序已改编到现有 Rust 行式路径。`storage.rs` 在同一事务 View 上有界累计直接存储表的实际行数和编码行值字节，`join.rs` 对直接存储叶的等值 INNER HASH JOIN 使用 `rows*pow(bytes,0.1)`；左侧完整且右侧精确权重或真实下界更大时左建右探，其余保持原方向。每侧最多读取 1025 项，以 1024 为完整扫描阈值；编码字节与 MO `SizeMap` 单位不同，不虚构 `Outcnt`。既有 Build 物化、Probe 流式、桶内顺序、Top-N 和投影列序未改，无新执行器、依赖、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**180 成功/0 失败/0 官方忽略**，tester exit 0，整份原文件严格完整通过；相对 `5a869ebf…` 仅第 201 行新增成功，丢失成功 0、新增失败 0，第 176–178、187–188、192、199、200、203 行保持成功。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字不变。两份均 0 异常、0 未执行，不加总。定向 Rust **30 通过/0 失败/0 忽略**；make build、fmt check、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105625 行。

本块接受 `bounded_inner_hash_join_build_probe_side_selection_subscope_accepted=true`、`inner_join_pair_emission_order_subscope_accepted=true`、`join_official_file_strict_accepted=true`。`ctas_follow_on_join_accepted=true` 仅限未改 `join/join.sql` 第 199–203 行的既有 CTAS 行集及后续 COUNT/ORDER BY+LIMIT 配对结果；`full_ctas_support=false`、`full_join_support=false`、`full_mo_statistics_optimizer_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`。MO overlay 的运行时统计与实际交换为 `Unverified`，缺少 `usearch.h`/`xxhash.h` 及纯 Go 模式的既有 CGO 依赖；Rust 根因已由旧/新配对方向和官方结果确认。完整统计优化器、通用 JOIN/CTAS/子查询、spill、事务隔离与锁、协议和完整持久恢复仍是缺口；既有 Top-N、混合批次 CTAS、mo_indexes、JOIN 流式、数值赋值及 IN/UNION/REAL 等子范围未改。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-inner-join-有界-buildprobe-侧选择与配对发射次序)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有界 Top-N 并列键堆语义，`5742fda6…`）：固定 MO 的定容堆比较、严格堆顶替换和 `container/heap` Init/Fix/Pop 已改编到 `query.rs::select_rows_with`。有限 ORDER BY+LIMIT/OFFSET 的并列键只比较排序键，无界全排序保持原 sequence 决胜；流式输入、聚合、预算和提前停止不变，无新依赖、执行器、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**179 成功/1 失败/0 官方忽略**，`subquery/subquery-with-in.sql`：**706/8/21**。相对 `a9500010…`，两份成功日志逐字一致，新增成功 0、丢失成功 0、新增失败 0；JOIN 第 201 行仍因上游 JOIN 配对输入次序失败，subquery 成功及失败日志逐字不变。两份均 0 异常、0 未执行，不加总。定向 Rust **30 通过/0 失败/0 忽略**；make build、fmt check、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105487 行。

本块接受 `bounded_top_n_equal_key_heap_semantics_subscope_accepted=true`，范围仅为有内存边界的并列键比较、堆替换和截断次序。`join_official_file_strict_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_ctas_support=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。固定 MO 的 INNER JOIN build/probe 统计选择尚未改编；旧式 result 打印的类型标记差不是完整 wire 验收。完整 JOIN/CTAS/子查询、通用物理行序、spill、事务隔离与锁、协议和完整持久恢复仍是缺口；既有混合批次 CTAS、mo_indexes、JOIN 流式、数值赋值及 IN/UNION/REAL 等子范围未改。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-有界-top-n-并列键堆语义)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（混合 INSERT 批次物理行集与无序 CTAS LIMIT，`581a072f…`）：固定 MO 的 8192 行 block 和 workspace 小批次合并边界已改编到 Rust 行式 redb 隐藏行键。无主键表按实际 INSERT 行数以 4096 为边界选择低段追加或 `1 << 62` 起始的大批次段，复用原二级索引、事务 View、扫描、LIMIT 和 CTAS；主键表不变，无新依赖、执行器、wire、spill、目录字段或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**179 成功/1 失败/0 官方忽略**，仅第 200 行新增成功，丢失成功 0、新增失败 0；第 201 行保留并列键 Top-N 顺序和元数据差。`subquery/subquery-with-in.sql` **706/8/21**，成功及失败日志逐字不变。两份均 0 异常、0 未执行，不加总。定向 Rust **27 通过/0 失败/0 忽略**，含 16 组故障/强杀恢复组合；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105347 行。

本块接受 `mixed_insert_batch_physical_row_set_subscope_accepted=true` 和 `ctas_unordered_limit_mixed_batch_row_set_subscope_accepted=true`，范围仅为上述隐藏行段及既有扫描/LIMIT/CTAS 行集。`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`、`join_official_file_strict_accepted=false`、`subquery_with_in_official_file_strict_accepted=false`、`selected_official_files_accepted=false`、`full_wire_metadata_verified=false`。完整 CTAS/JOIN/子查询、通用无序物理行序、ORDER BY tie、spill、事务隔离与锁、协议和完整持久恢复仍是缺口；既有 mo_indexes、JOIN 流式、数值赋值及 IN/UNION/REAL 等子范围保持。rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-混合-insert-批次物理行集与无序-ctas-limit)。

Confirmed（mo_indexes 完整 15 列通配投影，`0496fcf5…`）：固定 MO 的 `genInsertMOIndexesSql` 与 `index_metadata.go` 使用同一 15 列索引目录布局。Rust 复用现有 Schema、目录行、持久 ID、租户可见性、事务 View 和扫描预算，`query.rs` 仅允许已完整的 `SystemTable::Indexes` 通过通配完备性检查；其他部分系统表通配及目录写入继续拒绝。无新依赖、执行器、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放未改 `join/join.sql`：**178 成功/2 失败/0 官方忽略**，0 异常、0 未执行。相对 `a75338d…`，第 192 行新增成功，丢失成功 0、新增失败 0；第 176–178、187–188、199、203 行保持成功，第 200/201 行逐字不变。定向 Rust **18 通过/0 失败/0 忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105094 行。

本块接受 `mo_indexes_wildcard_projection_subscope_accepted=true` 和 `mo_indexes_complete_15_column_projection_accepted=true`，范围是单来源通配及既有过滤/标量子查询路径的 15 列投影。`full_mo_indexes_catalog_accepted=false`、`full_mo_catalog_support=false`、`system_table_wildcard_support=false`、`join_official_file_strict_accepted=false`、`ctas_follow_on_join_accepted=false`、`full_wire_metadata_verified=false`。固定 MO 的 CTAS LIMIT 只截断上游 batch，无序行集依赖 Go block/batch 物理布局；当前 Rust 行式 redb 路径没有同构布局，本块未改行序或 tie。完整目录元数据、CTAS 后续结果、subquery 原 8 条、spill、事务隔离与锁、协议和持久恢复仍是缺口，既有 JOIN/IN/CTAS 等子范围未改。subquery、rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-mo_indexes-完整-15-列通配投影)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（子 JOIN 与派生表探测侧流式，`8541b50f…`）：固定 MO 的 hashbuild 构建侧批次保存及 hashjoin/loopjoin Build→Probe→Finalize 已改编到现有 Rust 行式路径。`join.rs::execute_node` 每个节点仅物化有界 build 侧，probe 侧子 JOIN 逐行接入父哈希桶或嵌套循环；RIGHT 建左探右，FULL matched 补行、残差复验和父子共享候选预算保持。`scan_with` 去掉派生来源的 JOIN 第二次收集并传播停止，派生执行器自身结果预算及 APPLY 收集边界不变。无新执行器、依赖、wire、spill 或格式变化，最大格式 v66。

同一最终候选回放两份未改官方原文件：`join/join.sql` **177 成功/3 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。相对 `dd72825…`，两份成功及失败日志逐字一致，新增成功 0、丢失成功 0、新增失败 0；join 第 176–178、187–188、199、203 行保持成功，第 192、200/201 行及 subquery 原 8 条逐字不变。定向 Rust **37 通过/0 失败/0 忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、105033 行。

本块接受 `bounded_nested_join_probe_streaming_subscope_accepted=true` 和 `bounded_derived_join_probe_streaming_subscope_accepted=true`，范围是有界 build、流式 probe 及父聚合/Top-N/LIMIT。新增守护覆盖 30005 行内层匹配、嵌套父 COUNT=30001、父 LIMIT 1 提前停止和派生 probe 的确定性 Top-N。build 侧、派生执行器结果、哈希构建、聚合状态及客户端结果仍受原预算；`nested_join_fully_streaming_accepted=false`、`join_streaming_spill_accepted=false`、`ctas_follow_on_join_accepted=false`。双侧全流式、通用 spill、完整 JOIN/派生表和 wire 未验收，完整 mo_indexes、CTAS 后续结果、subquery 原 8 条、事务隔离与锁、协议和持久恢复仍是缺口。既有最终 JOIN 聚合/Top-N、数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围保持接受。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-子-join-与派生表探测侧流式)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（JOIN 最终产出流式聚合与有界 Top-N，`b4acd343…`）：固定 MO 的 Build/Probe/Finalize、定容 Top-N 和 LIMIT ExecStop 已改编到现有 Rust 行式路径。`join.rs::execute_node` 最终通过 `RowVisitor` 接入 `aggregate.rs::execute_with` 与 `query.rs::select_rows_with`，保留哈希/嵌套循环、残差复验、外连接补行、APPLY 和候选预算。子 JOIN 输入继续有界物化，原聚合、Top-N 和结果预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`join/join.sql` **177 成功/3 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。join 成功日志逐字不变，新增成功 0、丢失成功 0、新增失败 0；第 192 行不变，第 200/201 行从 JOIN 中间物化预算错误改分类为 CTAS 物理行序导致的结果/元数据差，仍保留失败。subquery 成功/失败日志逐字不变。定向 Rust **36 通过/0 失败/0 忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104905 行。

本块接受 `bounded_join_output_streaming_subscope_accepted=true`、`bounded_join_streaming_aggregation_subscope_accepted=true`、`bounded_join_top_n_streaming_subscope_accepted=true` 和 `join_limit_early_stop_subscope_accepted=true`，范围为最终 JOIN 到 COUNT/分组聚合、ORDER BY+LIMIT/OFFSET 和无排序 LIMIT。叶子/子 JOIN 输入、哈希构建、聚合状态和客户端结果仍受原预算；全管线流式、通用 spill、完整 JOIN 和 wire 未验收。官方 CTAS 后续 JOIN 结果差、完整 mo_indexes、subquery 原 8 条、事务隔离与锁、协议和持久恢复仍是缺口。既有数值赋值、CTAS、SOME/ANY、WHERE/HAVING、IN/UNION/REAL 子范围保持接受。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-join-最终产出流式聚合与有界-top-n)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（数值除法/取余结果的整数目标列共同转换，`fa16b07f…`）：固定 MO 的 INSERT SELECT 目标 `forceCastExpr`、浮点整数 `math.Round` 和范围检查已改编到 `schema.rs::coerce`。VALUES、INSERT SELECT 和 UPDATE 的共同写入边界将有限 `Cell::Float` 交给现有 `numeric_cast::cast`，复用有符号舍入、目标宽度检查、负值无符号拒绝和错误路径。现有 Float 除法、浮点取余、结果元数据、事务 View、鉴权、取消和预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`join/join.sql` **177 成功/3 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。相对紧邻候选，join 第 176–178 行恢复，新增成功 3 条、丢失成功 0 条、新增失败 0 条；第 192、200、201 行失败字段不变，仍分别是完整 mo_indexes 通配和 JOIN 4 MiB 中间物化限制。subquery 成功/失败日志逐字不变。定向 Rust **21 通过/0 失败/2 个既有条件忽略**，make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104832 行。

本块接受 `bounded_numeric_division_insert_assignment_subscope_accepted=true` 和 `division_remainder_integer_target_assignment_accepted=true`，范围仅为现有有限浮点 `/`、浮点 `%` 结果写入整数目标列，覆盖表列、常量、prepare、VALUES、INSERT SELECT 和 UPDATE。通用 DECIMAL 除法、完整 MO 算术类型提升、完整隐式转换、非有限值及完整数值 wire 未验收。既有 CTAS、SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持接受。完整 mo_indexes、JOIN 有界执行、subquery 原 8 条诊断/括号 UNION/二级索引预算及级联/mo_ctl、spill、事务隔离与锁、协议和持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-数值除法取余结果的整数目标列共同转换)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（CTAS SELECT 子句与 Schema 推导，`11e77ad7…`）：固定 MO 的 `CreateTable.AsSource`、`genAsSelectCols/buildTableDefs` 和 `Scope.CreateTable` 已改编到现有 Rust 查询与写入路径。CTAS 保留现有直接 SELECT 的 WHERE/ORDER BY/LIMIT/OFFSET，从查询推导持久 Schema，建表后在同一事务复用 INSERT SELECT；通配及未限定直接列保留 nullable/default/float display。原事务 View、鉴权、取消、写入和 JOIN 预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`join/join.sql` **174 成功/6 失败/0 官方忽略**，`subquery/subquery-with-in.sql` **706/8/21**，均为 0 异常、0 未执行。相对紧邻候选，join 第 199、203 行恢复，新增成功 2 条、丢失成功 0 条、新增失败 0 条；第 176–178、192 行失败字段不变，第 200/201 行仍由 JOIN 4 MiB 中间物化预算拒绝。subquery 成功/失败日志逐字不变。`insert_select` **6/6**、make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104709 行。

本块接受 `bounded_ctas_query_clause_subscope_accepted=true`、`ctas_limit_offset_query_clause_accepted=true`、`ctas_schema_inference_subscope_accepted=true` 和 `ctas_direct_column_default_inheritance_subscope_accepted=true`；既有 SOME/ANY、WHERE/HAVING、量化 IN、epoch 比较、括号 IN、REAL、DML IN、UNION 和独立/相关 IN 子范围保持接受。显式列定义/约束、集合操作来源、限定直接列默认值继承、完整 CTAS 类型/约束、无序扫描物理行序一致和后续大结果 JOIN 未验收。`full_ctas_support=false`、`ctas_follow_on_join_accepted=false`，完整 JOIN、子查询和 wire 未验收。数值 INSERT、完整 mo_indexes、诊断、括号 UNION、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-ctas-select-子句含-limitoffset与-schema-推导)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（SOME/ANY 量化比较与 WHERE/HAVING 聚合语义前置校验，`03b99395…`）：固定 MO 的 ANY/MARK 比较、WhereBinder 聚合拒绝和 HavingBinder 分组列约束已改编到现有 Rust AST 与子查询路径。等值 ANY 复用 IN 哈希/MARK，其余比较复用物化 rows 和比较预算；各查询自身的 WHERE 在参数与相关列绑定前拒绝聚合，HAVING 沿用既有 GROUP BY 检查。原 OuterScope、事务 View、鉴权、取消与预算保持，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **706 成功/8 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 746–753、944、952 行直接恢复，新增成功 10 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。两项新增及八项既有 IN 守护、REAL 各 1 项通过，`aggregate` **10/10**；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104476 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块接受 `bounded_any_some_scalar_quantified_comparison_accepted=true` 和有界 `any_some_quantified_comparison_accepted=true`，以及 `where_aggregate_semantic_validation_accepted=true`、`having_group_column_semantics_subscope_accepted=true`；既有 IN、REAL、DML IN、UNION 与相关引用子范围保持接受。行值 ANY、ALL、完整量化类型系统、完整 HAVING/诊断、子查询、JOIN、DML、REAL、UNION、派生表及 wire 未验收。通配符文案、括号 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-someany-量化比较与-wherehaving-聚合语义前置校验)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（IN 量化左操作数形状与 epoch 时间数值比较对齐，`e085fa80…`）：固定 MO 在量化谓词展开前拒绝左操作数子查询，并逐列绑定比较；Rust 在 `bind.rs` 复用只读 AST visitor 实现共同拒绝，在 `expr.rs` 复用 epoch 微秒和 DECIMAL 比较支持整数/DECIMAL 与 DATETIME/TIMESTAMP 双向组合。原 MARK、物化、哈希回退、OuterScope、事务 View 与预算不变，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **696 成功/18 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 339、624、634 行直接恢复，新增成功 3 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。八项 IN 相关守护及 REAL 各 1 项通过；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104162 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块只接受 `quantified_in_left_operand_shape_accepted=true` 和 `in_epoch_temporal_numeric_comparison_accepted=true`，既有括号 IN、REAL 声明、DML IN、UNION 对齐、独立/相关 IN 子范围保持接受；完整 IN 类型系统、ANY/SOME/ALL、子查询、JOIN、DML、REAL、UNION、派生表及 wire 未验收。DATE/TIME/浮点组合、HAVING 与诊断、括号 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-in-量化左操作数形状与-epoch-时间数值比较对齐)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（多层括号标量 IN/NOT IN 子查询形状归一，`bf843880…`）：固定 MO 递归 `select_with_parens` 保持括号子查询形状；Rust 在 `sql.rs::Bind` 将单元素且 Nested 链末端为 Subquery 的 `InList` 归一为 `InSubquery`，保留左表达式及 NOT。普通括号值和多元素列表不改，执行继续复用既有物化、MARK、哈希、OuterScope、事务 View 与预算，无新执行器、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **693 成功/21 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 1071、1072、1082、1083、1085、1086 行直接恢复，新增成功 6 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。新增形状、相关 IN、UNION IN、独立单列/行值 IN、DML IN 和 REAL 定向守护各 1 项通过；make build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、104030 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块只接受 `nested_parenthesized_scalar_in_shape_accepted=true`，既有 REAL 声明、DML IN、UNION 对齐、独立/相关 IN 子范围保持接受；完整子查询、JOIN、DML、REAL、UNION、派生表及 wire 未验收。第 553 行括号 UNION 解析、IN 类型扩展、ANY/SOME、HAVING 与诊断、1123/1124、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-多层括号标量-innot-in-子查询形状归一)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（REAL → DOUBLE 容器类型声明共同机制，`9fbf8c5d…`）：固定 MO 将 REAL 声明归一为 64 位 DOUBLE 并保留显示参数；Rust 在 `schema.rs` 复用 `Kind::Float`、`FloatDisplay`、赋值和持久路径，`sql.rs` 复用 DDL 浮点参数归一化，CAST 继续由 `numeric_cast.rs` 既有 REAL→FLOAT 负责。行值 IN、哈希、UNION、视图和重开路径未改，无新类型、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **687 成功/27 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 290 行直接成功，第 291–300、302 行共 11 条缺表级联恢复，新增成功 12 条、丢失成功 0 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。`scalar_float` 3/3、固定浮点守护 1/1、release build、fmt、inventory、diff check 和定向 Clippy 通过，inventory 为 408 个代码文件、103948 行。完整 `predicate_subqueries` 未重跑，上一候选 14 通过/3 失败不转写为本块结果。

本块只接受 REAL 作为 DOUBLE 的列声明、显示参数及现有执行复用子范围；完整 REAL 语义、类型系统、两文件合范围和完整 DML、子查询、JOIN、派生表及 wire 未验收。单列整数对 REAL 的 IN 类型扩展、ANY/SOME、双重括号、诊断、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-real--double-容器类型声明共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（UPDATE/DELETE IN/NOT IN 子查询共同机制，`e22f2639…`）：固定 MO 将 UPDATE/DELETE 目标列和原 WHERE 交给 SELECT 绑定；Rust 在行式写入路径复用既有子查询执行器，支持外层谓词中的独立及相关 IN/NOT IN。目标名/别名映射为 OuterColumn，持久 prepare、临时目标、显式事务和自动提交共用 selection 校验及执行器。独立哈希、相关按行求值、MARK 三态、事务 View、鉴权、取消和预算保持，无新引擎、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **675 成功/39 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 第 651/653 行直接成功，第 652/654 行结果级联恢复，新增成功 4 条、新增失败 0 条，其余失败字段不变；join 成功/失败日志逐字不变。新增 DML IN 2 项、JOIN 9 项和 relation binding 2 项守护通过；完整 `predicate_subqueries` 为 14 通过、3 失败，保留 EXISTS UNION 列数错误及两处 `rows_v1` 嵌套打开。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103880 行。

本块接受 `bounded_update_delete_in_subquery_subscope_accepted=true`，既有 UNION、独立/相关 IN 子范围保持接受；两文件合范围和完整 DML、子查询、JOIN、派生表及 wire 未验收。外层 EXISTS/标量子查询、SET 标量子查询、INSERT VALUES、LIMIT、IN 类型扩展、ANY/SOME、REAL、诊断、双重括号标量 IN、CTAS、完整 mo_indexes、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-updatedelete-innot-in-子查询共同机制)。

以下为各自历史候选记录，不覆盖本次验收。


Confirmed（UNION 分支共同类型对齐，`444a0177…`）：固定 MO 的 `buildUnion` 列数检查、`coalesce` 类型推导及 CAST 对齐已改编到现有 Rust 行式递归 UNION。分支先按原事务 View 和鉴权执行，再在 DISTINCT/ORDER/LIMIT 与子查询消费前转换两分支行；相同类型、NULL、既有整数/浮点、DECIMAL 和文本/数值子范围复用原转换 owner。括号 SELECT 分支展开，首分支列名保持；OuterScope、MARK、独立/相关 IN 缓存未改，无新集合运算引擎、依赖、wire、spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **671 成功/43 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 10 条新增成功、0 条新增失败；原 UNION 类别仅保留第 553 行双重括号解析边界，其余 43 条失败字段不变。join 日志逐字不变。新增 UNION 2 项、相关 2 项、独立行值 2 项、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 12 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103615 行。

本块接受 `bounded_union_branch_type_alignment_subscope_accepted=true` 和括号 SELECT 分支子范围，既有独立/相关子查询子范围保持接受；两文件合范围和完整 UNION、子查询、JOIN、派生表及 wire 未验收。剩余 43 条包括 REAL 及级联 12、其他表达式/类型 15、诊断 10、结果/元数据 3、UNION 解析 1 和两个单项类别；DECIMAL+浮点、混合有符号/无符号整数、通用相关 UNION、双重括号标量 IN、LATERAL、REAL、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-union-分支共同类型对齐)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（相关子查询外层引用共同机制，`b1cc3765…`）：固定 MO 的 parent/`CorrColRef` 外层绑定已改编为 Rust `OuterScope` 链。本地列优先，限定/未限定引用可解析父级和祖级；相关子查询按当前外层行重绑定并执行，独立子查询保留物化、EXISTS 和 MARK 索引缓存。派生表内部保持非 LATERAL，HAVING 对外层列仍执行分组规则；原事务 View、逐来源鉴权、取消和资源预算不变。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **661 成功/53 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 59 条新增成功、0 条新增失败；原相关拒绝 50 条直接通过、8 条改由 UNION 或双重括号标量 IN 阻断，另有 9 条未限定外层名称错误通过，改分类未通过案例不计收益。join 日志逐字不变。新增 2 项相关窄测、独立行值 2 项、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 10 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、103268 行。

本块接受 `bounded_correlated_outer_reference_subscope_accepted=true`，既有独立单列/行值 IN 子范围保持接受；两文件合范围和完整子查询、JOIN、派生表及 wire 未验收。剩余 53 条包括 REAL 及级联 12、UNION 11、其他表达式/类型 15、诊断 10、结果/元数据 3 和两个单项类别；通用 UNION、双重括号标量 IN、LATERAL、REAL、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-相关子查询外层引用共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（独立行值 IN/NOT IN 共同机制，`72955c7c…`）：固定 MO 的行比较展开和 MARK 三态已改编到现有 Rust 子查询缓存。多列非空可哈希行使用复合键 bucket，含 NULL 右行逐行残差复验；任一列确定不等优先于其他列 NULL，匹配优先于 UNKNOWN，NOT IN 只否定最终非 NULL MARK。不兼容类型回退原扫描与比较预算，单列路径、4 MiB 上限、取消、事务 View 和逐来源鉴权保持，无 spill 或格式变化。

同一最终候选回放两份未改官方原文件：`subquery/subquery-with-in.sql` **602 成功/112 失败/21 官方忽略**，`join/join.sql` **172/8/0**，均为 0 异常、0 未执行。相对紧邻候选，subquery 原行值拒绝有 36 条转为成功、27 条仍由其他类别阻断、0 条新增失败；join 结果与失败字段不变。新增 2 项行值窄测、单列 IN 3 项和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 8 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、102756 行。

本块只接受 `bounded_independent_row_valued_in_mark_hash_subscope_accepted=true`，相关外层引用、两文件合范围和完整子查询、JOIN、派生表及 wire 未验收。剩余 112 条包括相关引用 58、名称绑定 15、REAL 及级联 12、UNION 9、其他表达式/类型 9 和其他小类别；通用 UNION、REAL、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-独立行值-innot-in-共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（独立单列 IN/NOT IN 子查询有界哈希 MARK Probe，`52fa6603…`）：固定 MO 的子查询 MARK 改写和 hashjoin/loopjoin Build/Probe 已核对。Rust 在同一子查询物化缓存上建立一次 typed-key bucket，保留匹配、未命中、NULL 三态及桶内原比较复验；空集、重复键、null-only、有符号/无符号整数和有限浮点正负零有窄测。DECIMAL、JSON、向量、非有限浮点、混合运行时键及不兼容左值保留原扫描与比较预算。构建另有 4 MiB 上限和取消检查，无 spill。

同一最终候选回放两份未改官方原文件：`join/join.sql` **172 成功/8 失败/0 官方忽略**，原第 187–188 行进入成功日志；`subquery/subquery-with-in.sql` **566/148/21**，均为 0 异常、0 未执行。join 其余失败字段与上一候选一致；subquery 剩余为行值、相关、名称绑定、UNION、表达式/类型、诊断和结果差异等类别。其相对 11 月 13 日历史日志的成功 SQL 多重集新增 13、丢失 0 不归因于本块。新增 3 项窄测和 JOIN 9 项守护通过；完整 `predicate_subqueries` 为 6 通过、3 失败，保留未改的 EXISTS/写事务存储失败。release build、fmt、inventory、定向 Clippy 和 diff check 通过，inventory 为 408 个代码文件、102466 行。

本块只接受 `bounded_independent_single_column_in_mark_hash_subscope_accepted=true`，两文件合范围和完整子查询、JOIN、派生表及 wire 未验收。相关/行值/多列子查询、通用 UNION、CTAS、完整 mo_indexes、数值 INSERT、spill、事务隔离与锁、协议及持久恢复仍是缺口。两份结果不加总，rightjoin/fullouterjoin 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-15-独立单列-innot-in-子查询有界哈希-mark-probe)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（JOIN 等值哈希候选工作路径，`85e5a953…`）：固定 MO 的等值条件拆分、hashbuild/hashjoin 状态机、残差复验及 FULL 匹配位图已改编到现有 Rust Node 树。可证明同键表示的 AND 跨侧直接列等值使用有界 Build/Probe；RIGHT 建左探右，其余建右探左，重复 bucket 保持原始行序，完整 ON 逐候选复验。混合数值、DECIMAL、BOOL、JSON、向量、不同精度时间及其他不安全共键表达式保留嵌套循环。

同一最终候选回放三份未改官方原文件：fullouterjoin 90/0、join 170/10、rightjoin 16/0（成功/失败），均为 0 官方忽略、0 异常、0 未执行。fullouterjoin 第 109 行和 join 第 185–186 行已进入成功日志，fullouterjoin 与 rightjoin 整文件严格完整通过。9 项 Rust 守护及 release build、fmt、inventory、定向 Clippy、diff check 通过，inventory 为 408 个代码文件、102206 行。严格库 Clippy 仍只在未改的 `sql.rs:900 collapsible_if` 失败。

本块接受有界等值哈希 JOIN 子机制，三文件合范围和完整 JOIN/派生表能力未验收。哈希构建、候选、输出与取消均有预算，无通用 spill。join 剩余子查询比较预算、完整 mo_indexes 通配、CTAS 及缺表级联和数值 INSERT 类别保持；NestedJoin alias、LATERAL/相关派生表、多来源持久视图、通用 EXPLAIN 与其他表达式类别也保持缺口。事务隔离与锁、协议、DDL/索引剩余能力和持久恢复继续按各自机制推进。三份结果不加总，leftjoin 和 from-subquery 未重跑；未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐文件证据与审计](mo-regression.md#2026-11-15-join-等值哈希候选工作路径)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DROP/ADD PRIMARY 原子主键替换，`96ed07b1…`）：有序双操作主键替换、复合主键删成员后的剩余主键、类型化 rekey、二级索引和 mo_indexes/SHOW 同源投影已实施。固定 MO 计划重建和 copy 预检改编为现有 redb 事务内预检、写集准备和一次提交；无新依赖或格式版本。

同一最终候选的 `secondary_index_alter.sql` 58/0、`primary_key_transfer.sql` 33/0、`secondary_index_create.sql` 66/0 均零忽略完整通过，`index_metadata.sql` 86/3 仅保留 FULLTEXT 及 statistics/DROP 级联。17 项集成守护和 1 项故障恢复矩阵通过；release build、fmt、inventory 和 diff check 通过。严格 Clippy 在未改基线代码上的两个既有位置失败，未夹带清理。

本块不接受完整 ALTER 或完整主键/索引 DDL。其他多操作、单独 DROP PRIMARY、视图 nullability 全量迁移、FULLTEXT、会话变量/PREPARE、事务隔离与锁、协议和持久恢复仍按共同机制推进。create_index 与 join 未重跑，不更新旧计数；四份结果不加总，级联不算独立收益。未跑 make check、1009 或历史长清单，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐行证据与审计](mo-regression.md#2026-11-14-dropadd-primary-原子主键替换)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（非 LATERAL 派生来源 JOIN 共同机制，`adbc4015…`）：普通表与非 LATERAL 派生查询已共用有界 JOIN/逗号来源绑定、准备和物化，保留独立派生 schema/列别名、合并后 ON 绑定、同事务 View、逐对象鉴权、取消和连接预算。无别名派生输入可参与非限定绑定和通配展开；实现通过回调注入保持内核模块无环。

同一最终候选回放五份未改官方原文件，合计 **429 条、355 成功、74 失败、0 忽略、0 异常、0 未执行**。只有 `join/rightjoin.sql` 以 **16/0/0/0/0** 严格完整通过；from-subquery、join、leftjoin、fullouterjoin 分别为 **57/18**、**161/19**、**47/21**、**74/16** 成功/失败，五文件合范围未验收。24 项最小 Rust 守护及 build/Clippy/fmt/inventory/diff check 通过，inventory 为 405 个代码文件、98197 行。

剩余失败已逐行分类为表达式、文本/复合主键及级联、CTAS/EXPLAIN、`mo_ctl`、GROUP_CONCAT 修饰、USING/NATURAL、括号 JOIN 来源和既有候选对预算，不据此推算修复收益。LATERAL/相关派生表、混用逗号与 JOIN、多来源持久视图、通用 spill 和完整 wire 仍未完成；事务隔离与锁、协议、DDL/索引和持久恢复等硬域继续按各自机制推进。未跑 make check、1009、历史长清单或其他已交付 SQL 子块，未修改官方输入/tester/comparator，未清理 target 或触碰现有 MO 容器和数据。[逐文件证据与审计](mo-regression.md#2026-11-14-非-lateral-派生来源-join-共同机制)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（TEXT 两文件块，`111d5f11…`）：未改 `dtype/text.test`、`dtype/text_1.sql` 在同一最终候选分别为 **103/0/0/0/0**、**268/0/0/0/0**（完整/忽略/失败/异常/未执行），原 34 新增严格完整 **2** 份。44 项 Rust 通过、1 个既有条件忽略，Go 7 项通过，build/Clippy/fmt/inventory/diff check 通过。

本块接受 TEXT 宽度、直接字符串常量 VARCHAR/CHAR(0) 元数据、混合 `+/-/*`、直接数字写入、三参数切片类型、CHAR/VARCHAR 与 TIMESTAMP CAST、UPDATE LIMIT、首次出现组序、RIGHT JOIN 右侧主序及 TEXT UNION/UNION ALL。其他 UNION 类型提升、INSERT SELECT UNION、持久 UNION 视图和通用 UPDATE 排序仍未开放；单机 staged 写入、权限、事务视图与预算保持，ADR 0122 不变。

最终候选只执行这两份官方原文件；其余 **1007** 份未执行，其中原 34 剩余 **32** 份。`string_expansion_stage_accepted=false`，完整 MO 替代和完整 wire 未验收，历史失败与其他已交付子块未重跑、不加总。未跑 make check、1009、历史长清单或全仓 Go 检查；未触碰现有 MO 容器或数据。[逐文件证据与审计](mo-regression.md#2026-11-14-text-完整两文件块)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（generate_series 原文件块，`c2eea141…`）：未改 `function/table_func_generate_series.test` 从旧候选 **29/27/0/0** 到最终 **56/0/0/0**，原 34 新增严格完整 **1** 份、剩余 **31** 份未在本候选执行。日期时间系列、固定种子随机表函数、相关整数 `CROSS APPLY` 与对应 EXPLAIN 已在该原文件边界内接受；20 项最小 Rust 守护及 build/Clippy/fmt/inventory/diff check 通过。

文本起止参数的计划输出为 VARCHAR，按起止文本最大 scale 显示；显式 DATE/DATETIME 参数保持 DATETIME。随机实现移植 Go `math/rand` 并保留 BSD 许可。APPLY 仅限一个存储左表和一个相关整数系列右来源，复用真实准备、逐表鉴权、系统表可见性、取消与 JOIN 预算；通用 `LATERAL`、`OUTER APPLY`、多左表 APPLY、其他相关表函数和持久表函数视图仍是缺口。未新增依赖、ABI、wire 结构或持久格式变化，格式保持 v64。

最终候选只执行这一份官方原文件；其余 1008 份未执行，字符串整块和完整 MO 替代未验收。首个 runner 启动超时及中间 55/1 候选均留档，不与最终结果加总。未跑 make check、1009、历史长清单、已交付 INSERT/JSON/LIMIT 子块、全仓 Go race/vet 或 make experiments；未触碰现有 MO 容器或数据。[逐文件证据与审计](mo-regression.md#2026-11-14-generate_series-完整原文件块)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（LIMIT/OFFSET 子块，`9b7c953d…`）：完整 UINT64 OFFSET、存储/派生/聚合/整数系列行流和稳定 Top-K 已实施，官方 `dml/select/limit.sql` 27/27。普通客户端最终结果预算保持；INSERT SELECT 仍保存转换行与序列化写集，无通用流式写集或 spill。以下历史候选中的系列十万行预检、派生累计物化及 INSERT SELECT 4/16 MiB 限制由 [ADR 0120](adr/0120-streaming-limit.md) 接续，不据此宣称完整大结果能力。


Confirmed（BASE64/SERIAL 与无别名单来源派生表，`46e2ad26…`）：在当前头先复现 `function/func_encode_decode.sql` **46/61/0/0**，实现后该原文件 **107/0/0/0**，新增严格完整 **1** 份，在原 34 外。与已通过的另一份 `func_decode_encode.sql` 不同。最终同一冻结二进制串行回放 **47** 份未改官方原文件，其中 **46** 份严格完整，旧 45 份在本候选直接重跑保持、不计新增；OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。原 34 在最终范围仍执行 **12** 份、新增 **0** 份，另 **22** 份未在最终范围执行；其余 **962** 份未在最终 47 范围执行，包含那 22 份，不相加。

用户可见变化：TO_BASE64/FROM_BASE64 支持既有有界文本转换、NULL 与无效编码；TO_BASE64 也接受向量原始小端字节。保留固定 MO 的标准有 padding 编码、解码忽略 CR/LF、允许非零尾部未用位、无效编码返回 NULL，以及 FROM_BASE64 按原输入 DecodedLen 返回整个缓冲区（padding/换行可能留下尾 NUL）的行为。内核返回类型为 TEXT/BLOB，沿用现有网关映射，不改 wire。SERIAL 任一值 NULL 则返回 NULL，SERIAL_FULL 编码 NULL；来源整数宽度/符号、BOOL、FLOAT32/64、DECIMAL64/128、文本/二进制及 VECF32/64 按固定 MO 元组格式编码，输出 VARCHAR 并保留任意字节。MIN/MAX 复用既有字节比较。SERIAL_EXTRACT(data, index AS type) 用真实 AST 保存目标类型；NULL 传播、负/越界索引诊断、固定类型不匹配诊断，以及 Varlena 按目标字节解释均有验证。小端向量使用安全字节读取，不按声明维度补字节。

单个非 LATERAL 派生来源现在允许省略别名，复用现有事务视图、权限/租户检查、八层深度与 4 MiB 物化预算；无别名来源只能使用非限定列名，重复列名仍拒绝。未新增派生表连接或 LATERAL 能力。SERIAL_EXTRACT 公开语法要求 AS 类型，直接公开内部三个参数的写法仍拒绝。

407 项构建输入冻结。固定 MO 编码方法仅替换分配器为 Go append，431 组编码与 Rust 原型及原型解码往返一致；其中两组 DECIMAL64 原始系数超出 SQL DECIMAL(18) 精度，未冒充可接受 SQL。429 组合法 SERIAL 样本及 274 组 Go 标准 BASE64/MO 缓冲区样本，共 703 组在最终生产 SQL 路径核对一致；未运行完整 MO 引擎。32 项不同 Rust 窄测（含未信任字节前缀、取消、预算、失败写入原子性、聚合、绑定、派生表和预处理），1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory、diff 检查通过；重复回放/测试次数不加总。inventory 为 398 个代码文件、91360 物理行，每个文件行数见 code-size-report.md。

`accepted_encode_decode_file=true` 仅指新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（47 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。SERIAL/提取限已验收的数值、文本/二进制和向量；日期/时间、JSON、DECIMAL256 等仍拒绝，不宣称完整 MO 隐式类型推断、批次错误顺序或完整元组类型。负索引、截断/未知格式和非有限/非整元素向量安全拒绝；目标 DECIMAL 采用声明 scale 解读编码系数。每值输入/输出限 4 MiB，循环分块检查取消，无新的持久化函数视图或存储格式。

本轮另行探索的 `function/func_like.test` **40/8/0/0** 未纳入最终范围、不提升：原行 13 值正确，但正确标签/BOOL 与旧期望标签/VARCHAR 冲突；原行 46–52 的七处 JSON_EXTRACT/JSON_UNQUOTE 仍未实现，不将 JSON 扩成共同前置。其余历史 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE、RTRIM/LTRIM/REPEAT/SPACE/SUBSTRING/LIKE operator/FIELD/TEXT 等未在本轮最终回放，不提升状态。OCT 的官方 issue#3156 忽略保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份原文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。新增 base64 0.22.1（MIT OR Apache-2.0，无新增传递依赖；纯内存转换，不新增 I/O/网络或凭证），复用既有预算与取消；NOTICE 保留 MO/FoundationDB 编码许可。无 ABI、持久格式、配置或部署变更，未触碰现有 MO 容器。编译接入失误、测试假设与更正均留在审计，不改官方 tester 迎合。

[逐文件、来源与审计](mo-regression.md#2026-11-14-base64serial-与无别名单来源派生表)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（SPLIT_PART 计数列转换与四文件验收，`5ebc737c…`）：当前头十份原文件基线中，另一个 SPLIT_PART 文件 **21/1/0/0**，HEX/INSTR/SUBSTRINGINDEX 三份已完整；后者只补验收、未重做实现。修复后同一冻结二进制串行回放 **46** 份未改官方原文件，其中 **45** 份严格完整，OCT **45/0/1/0** 仍含一条官方忽略、不算严格完整。仅新增四份完整验收，旧 41 份在本候选直接重跑保持，不计新增。原 34 在最终范围仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；其余 **963** 份未在最终 46 范围执行，包含那 22 份，不相加。

用户可见变化：直接 SPLIT_PART 投影在拆分前先验证整数计数列的 UINT32 范围；后行负数会先于前行零值的拆分错误报出。signed INT8/16/24/32 负数按固定 MO 列转换诊断为 uint，INT64/UINT64 窄化沿用 uint32；NULL 计数跳过。仅限无 WHERE/LIMIT、一个直接 SPLIT_PART 加普通列/常量投影，前两参数为文本列或文本/NULL 常量、第三参数为直接整数列，带括号/别名可用。其他函数/多个 SPLIT_PART、计数表达式、过滤与 LIMIT 保持既有路径；不提前执行跳过分支或 EXISTS 投影。复用既有 scalar 拆分与 numeric_cast，不改变标量/参数负数诊断、输出元数据、预算、取消、失败写入原子性及持久视图 gate。未宣称通用向量执行、MO 批次划分或任意表达式错误顺序完成。

404 项构建输入冻结。840 组十种整数列宽、边界、NULL/零/负数/越界、行顺序与 NULL 文本在固定 MO 摘取 cast/SplitSingle、Rust 原型及生产 SQL 路径逐项一致；源码实验仅以等义 map 替代 NULL bitmap 类型，不改转换和拆分函数体，未运行完整 MO 引擎/优化器。13 项不同 Rust 窄测、1 项普通/预处理真实客户端及 build、库 Clippy、fmt、inventory 通过；重复测试次数不加总。原始 Go 摘取实验两次依赖编译失败与只读路径错误均保留在审计中。

`accepted_split_count_file=true`、`accepted_hex_file=true`、`accepted_string_instr_file=true`、`accepted_string_substringindex_file=true` 仅指四份新原文件；`accepted_oct_file=false`、`selected_scope_accepted=false`（46 合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。十份基线合范围仍未接受。RTRIM/LTRIM **152/2/0/0**、REPEAT **107/1/0/0**、SPACE **55/0/2/0**、SUBSTRING **255/4/0/0**、LIKE operator **156/4/0/0**、encode_decode **46/61/0/0** 均只在实现前已交付二进制复现，未在最终新二进制重跑、不提升。前五份仍是已登记元数据/测试器或跨能力缺口；BASE64/SERIAL 未实施。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及其他历史缺口不提升。

官方 case/result/resources、固定 tester、比较器和 wire 均未改；每份文件串行独立引擎/JVM，不是跨领域端到端。metadata_compared=true、full_wire_metadata_verified=false。遵从用户要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments。无新依赖、ABI、持久格式、配置或部署，未触碰现有 MO 容器。

[逐文件、来源与审计](mo-regression.md#2026-11-14-split_part-计数列转换与四文件验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（有界 OCT/IS UNKNOWN 与 LOCATE 验收，`e8c0e2dd…`）：当前头先复现 OCT **39/6/1/0**、LOCATE **95/0/0/0** 与 encode_decode **46/61/0/0**。修复后在同一冻结二进制串行回放 **42** 份未改官方原文件，严格完整 **41** 份；OCT 为 **45/0/1/0**，六处真实失败已消除，但保留一条上游忽略，**不算严格完整**。仅新增 LOCATE 一份严格完整验收（基线已通过，未重做实现）；此前 40 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次仍执行 **12** 份、新增严格完整 **0** 份，另 **22** 份未在最终范围执行；全部其余 **967** 份未在最终 42 范围执行，包含那 22 份，不相加。

用户可见变化：OCT 文本按 DATETIME(6)、DATE、signed i64 顺序解析；日期取年份，TIMESTAMP 按执行会话时区取年份。浮点采用与固定 MO printf 后 ParseInt/ParseUint 相同的取整与范围诊断，包含负零拒绝；输出保持 DECIMAL(38,0)。文本输入上限 64 字节，超预算明确拒绝；日期时间词法只扩展现有 parser 与固定 HH:MM:SS[.digits] 回退，未宣称覆盖 MO 全部宽松日期语法。IS UNKNOWN/IS NOT UNKNOWN 分别检查 NULL/非 NULL，返回 BOOL，保留子表达式错误，不做 truth 转换；普通/预处理、条件、聚合及 DML 共用 owner。新持久 OCT 与 UNKNOWN 视图仍拒绝，未改持久格式。

402 项构建输入冻结。336 组输入在固定 MO 摘取的 oct/octFloat/OctString、原日期 parser/decimal formatter 与 Rust 原型一致；生产 SQL 中 328 组相同，另 8 组由既有非有限参数或 FLOAT32 越界入口提前拒绝，**不是 336 组全路径一致**。源码实验未运行完整 MO 引擎/优化器。54 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；1 项要求 v60 reader 的既有条件测试未运行。

`accepted_locate_file=true` 仅指 LOCATE；`accepted_oct_file=false`、`selected_scope_accepted=false`（42 文件合范围含 OCT 忽略）、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。本轮 encode_decode 基线仍 **46/61/0/0**（BASE64/SERIAL 缺口），未在新二进制重跑，不提升；此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四份失败和更早登记缺口未重跑、不提升。原 34、历史失败合范围和字符串整块继续未验收。

[逐文件、来源与审计](mo-regression.md#2026-11-14-有界-octunknown-与-locate-验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DATE LIKE 与四份原文件，`64826fd3…`）：当前头先复现五份原文件，其中 LPAD/RPAD **110/0/0/0**、CONCAT_WS **53/0/0/0**、UPPER/LOWER **28/0/0/0** 已严格完整，本次只补验收、不重做实现；LEFT 为 **99/1/0/0**，行 98 的 DATE 列 LIKE 被类型检查拒绝。修复后同一冻结二进制串行回放 **40** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。新增验收四份（LEFT **100/0/0/0**），其余 36 份在本候选重跑保持，不计新增、不跨候选加总。原 34 本次执行 **12** 份、新增验收 **2** 份（LPAD/RPAD、CONCAT_WS）、另 **22** 份未在最终范围执行；全部其余 **969** 份未在最终 40 范围执行，包含那 22 份，不相加。

用户可见变化：普通 LIKE/NOT LIKE 的任一参数支持 DATE，复用现有 DATE 规范 YYYY-MM-DD 值和类型化字符串转换；NULL 传播。固定 MO 的 LIKE 使用 fixedTypeMatch，DATE 可隐式转字符串；ILIKE 的 checkFn 不同，DATE ILIKE 仍明确拒绝，DATETIME/TIMESTAMP/TIME 也不扩展。本次只改 Rust 绑定和 LIKE 参数转换，不重做 LEFT、padding、CONCAT_WS、大小写转换；保留匹配器、标签、预算/取消及新增持久 LIKE 视图 gate。

400 项构建输入冻结。404 组日期/模式/两侧方向/NULL 在固定 MO 原 Date parser/formatter 与摘取的 regularMatchForLikeOp、Rust 原型和生产 SQL 参数路径逐项一致；这是源码对照实验，未运行完整 MO 引擎/优化器或全部常量优化路径。18 项不同 Rust 窄测通过，另 1 项要求 v50 reader 的既有条件测试未运行；1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过。首次 Rust 命令误写 date 测试目标、冻结后的编排脚本误读不存在的报告路径均已修正留证，后者在官方 SQL 开始前退出；没有重复编译或替换冻结候选来混算。

探索失败保留：`function/func_string_oct.test` 在本轮实现前已交付二进制上为 **39/6/1/0**，含 1 条上游忽略；六失败涉及越界诊断、文本/CHAR 来源和 IS UNKNOWN。未在最终候选重跑，不算严格完整，不提升状态；五份探索合范围仍未接受。encode_decode（BASE64/SERIAL）与此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败本轮未重跑、不提升；更早已登记缺口保持。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；metadata_compared=true 不能证明完整 wire 元数据一致，full_wire_metadata_verified=false。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立源码实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指 DATE LIKE 与四份新验收、36 份直接回归的 **40 文件子范围**，`accepted_date_like_subscope=true`；`round_exploratory_scope_accepted=false`、`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`。旧失败合范围与字符串整块仍未通过，不将新四份与旧二进制结果相加。

[逐文件、来源与审计](mo-regression.md#2026-11-14-date-like-与-padding-拼接大小写四文件验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（POSITION 与有界标量 EXPLAIN，`b7fc8fc2…`）：当前已交付头上先复现 POSITION 原文件 **6/13/0/0**；实现后同一冻结二进制串行回放 **36** 份未改官方原文件，全部严格完整，失败/忽略/异常/infra 为 0。仅新增 `function/func_string_position.test` **19/0/0/0** 一份（原 34 外），此前 35 份在本候选重新回放保持，不计新增、不跨候选加总。原 34 本次执行 **10** 份、新增 **0**、另 **24** 份未在最终范围执行；全部其余 **973** 份未在最终 36 范围执行，包含那 24 份，不相加。

用户可见变化：`POSITION(needle IN haystack)` 通过 Rust 方言归一到既有 LOCATE 两参数 owner，复用类型化转换、Unicode 15 简单大写、字符位置、NULL、4 MiB 输入预算及取消边界；保留函数名大小写和普通逗号式结果标签。公共逗号调用拒绝，AST Display 的逗号式仅用于内部 sanitized shape 复验；不通过文本重写/参数拼接执行 SQL。新增持久视图/default/check 沿用原 gate。

EXPLAIN 仅接受无 FROM、无额外查询子句、无子查询/聚合的标量 SELECT。经完整形状校验、真实 SELECT 准备绑定与普通 SELECT 鉴权后，报告实际单行空来源的 Project / Values Scan；不执行投影，不展示未采用的优化。计划标题为 `TP QUERY PLAN`，第二行保留固定 MO formatter 的箭头缩进与尾空格。FROM（含 DUAL）、WHERE/ORDER/LIMIT/DISTINCT/UNION、ANALYZE/VERBOSE/FORMAT 及其他语句明确拒绝；不宣称一般查询优化器或 EXPLAIN 已完成。

399 项构建输入冻结；403 组字符串/NULL 输入在固定 MO 摘取行逻辑、Rust 原型与生产 SQL 路径逐项一致。固定 MO 原 parser 确认 IN 语法、逗号调用拒绝及大小写表头；explain 格式核对仅为源码摘取 formatter 与源码检查，未运行完整 MO 优化器/引擎。21 项不同 Rust 窄测、1 项普通/预处理真实客户端，以及 build、库 Clippy、fmt、inventory 通过；重复运行不加总。首次谓词转字符串测试假设已移除；crate 名误写、继承 Git 环境导致基线版本校验失败、完整 explain 包因缺 usearch.h/xxhash.h 编译失败及 parser 负例的 panic 均保留审计。

官方 case/result/resources、固定 tester、比较器和 wire 均未改。每份文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。按用户本轮要求未跑 make check、1009、历史守护、全仓 Go race/vet、旧读取器或 make experiments；target 内独立实验不启用产品实验 feature。无新依赖、ABI、持久格式、配置或部署变化，未触碰现有 MO 容器。

`selected_scope_accepted=true` 仅指本次 POSITION 与直接回归的 36 文件子范围，`accepted_position_subscope=true`。encode_decode（BASE64/SERIAL）及此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败未在本候选重跑、不提升；更早 FIELD/HEX/REPEAT/RTRIM/LTRIM/SUBSTRING/SPACE/LIKE/insert_with_function/TEXT 状态保持。旧 29 文件、其他历史失败合范围与字符串整块仍未验收（`prior29_scope_accepted=false`、`string_expansion_stage_accepted=false`）。

[逐文件、来源与审计](mo-regression.md#2026-11-14-position-与有界标量-explain-子范围验收)。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（字符串搜索与切片原文件验收，`627e64cd…`）：本轮沿用已交付 CRC32 二进制，产品源码、构建输入和运行语义未改；七份所选原文件在当前头初次回放均已严格完整，无需重做实现。随后在同一冻结二进制上重新串行执行 **35** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。仅新增 REVERSE、OCTET_LENGTH、INSTR、MID、SPLIT_PART、SUBSTRING_INDEX、SUBSTR **七份原文件验收，均在原 34 内**，其余 28 份保持，不计新增。原 34 本次执行 **10** 份、新增验收 **7**、另 **24** 份未在最终范围执行；全部其余 **974** 份未在最终 35 范围执行，包含那 24 份，也包含本轮另行探索的两个失败文件，不相加。[逐文件与审计](mo-regression.md#2026-11-14-字符串搜索与切片七份原文件验收)。

本轮探索另行保留失败：`function/func_encode_decode.sql` **46/61/0/0**（17 处 BASE64 调用未实现、18 处 serial/serial_full 调用未实现、26 处 serial_extract 语法拒绝）；`function/func_string_position.test` **6/13/0/0**（12 处 POSITION 表达式拒绝、1 处 EXPLAIN SELECT 拒绝）。两份不在最终 35 文件子范围内，未修复、不算通过；不把 serial、向量序列化、派生表或 EXPLAIN 扩成共同前置。此前 CONV/BIN/FIND_IN_SET/REGEXP_REPLACE 四失败及更早登记缺口未重跑、不提升；旧 29 文件、其他历史失败合范围和字符串整块仍未通过。

397 项构建输入与 HEAD/已交付 manifest 逐项一致，官方 case/result/resources、固定 tester、比较器与 wire 均未改。每个原文件串行独立引擎/JVM，不是跨领域端到端；完整 wire 元数据未核。`make inventory` 通过且逐文件物理行数报告无变化；本轮只新增验收证据与文档，未重编译、未新增实现实验、未跑 Rust/Go 单测、Clippy、make check、1009、历史守护或旧读取器。无依赖、配置、ABI、权限、存储或部署变化，未触碰现有 MO 容器。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（CRC32 原文件子范围，`627e64cd…`）：同一冻结二进制仅串行执行 **28** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。`function/func_crc32.sql` 从本轮已交付候选 `79f42b71…` 重新复现的 **39/29/0/0** 转为 **68/0/0/0**；仅新增严格完整 **1 份，在原 34 外**，既有 27 份保持，不计新增。原 34 仍只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 **981** 份未在最终候选执行，包含那 31 份，不相加。[逐文件、固定源码与审计](mo-regression.md#2026-11-14-crc32-子范围验收)。

用户可见变化：CRC32 按 IEEE 对文本/BLOB 原字节及有界非数字 JSON 的 MO ByteJSON 计算，返回 UINT32；SQL NULL 传播，数字 JSON 与未接入类型转换明确拒绝。`@a` 复用原会话变量表，接入大小写不敏感的 TEXT/NULL 读取、执行时动态取值、同批 SET staged 读取及失败原子性；原 SET/EXECUTE USING 的非文本变量能力保留。新持久变量表达式和 CRC32 视图拒绝，不改变持久格式。新增锁定 crc32fast 1.5.3（MIT OR Apache-2.0），输入/ByteJSON 输出各限 4 MiB，节点与 64 KiB 哈希块检查取消。无 ABI、权限策略或部署变化，未触碰现有 MO 容器。

147 组固定 MO Go/Rust 原型 ByteJSON 字节及 checksum 相同，最终生产 SQL checksum 再次全同；22 项不同 Rust、1 项普通/预处理真实客户端、库 Clippy/build/fmt/inventory 通过。初次新测试断言和预算输入长度假设修正留证；首轮真实客户端发现 CRC32 使用了仅供 UINT64 的 Cell::UInt，已在 Rust 改为现有 UINT32 所需 Cell::Int，不改 wire。397 份构建输入与官方输入/resources/tester 不变，完整 wire 元数据未核。

只有当前 28 文件子范围通过。CONV 大文件、BIN、FIND_IN_SET、REGEXP_REPLACE 及更早登记失败未在本候选重跑、不提升；旧 29 文件及其他历史失败合范围、字符串整块仍未通过。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。

以下为各自历史候选记录，不覆盖本次验收。

Confirmed（DUAL 与 RIGHT/前后缀原文件子范围，`79f42b71…`）：同一候选仅串行回放 **27** 份未改官方原文件，全部严格完整通过，失败/忽略/异常/infra 为 0。`function/func_string_startsWith_endsWith.test` 从已交付基线 `66237924…` 的 **26/5/0/0** 转为 **31/0/0/0**；`function/func_string_right.test` 基线与最终均为 **28/0/0/0**，仅新增原文件验收、未重做 RIGHT。新增严格完整验收 **2 份，均在原 34 外**；此前 25 份回归保持，不计新增。原 34 仍只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 **982** 份未在最终候选执行，包含那 31 份，不相加。[逐文件、固定源码及审计](mo-regression.md#2026-11-14-dual-与-right-前后缀子范围验收)。

用户可见变化：Rust SQL 编译入口按固定 MO 将未限定库名的 DUAL（包括反引号/大小写及简单别名）归为单行无列来源；`db.dual` 保留真实表查找与准备/执行鉴权，撤权立即生效。先验证完整 SQL 形状再归一，不丢弃未实现修饰；已有过滤/聚合、参数、派生/标量子查询与 INSERT SELECT 复用原 owner。DUAL JOIN、表修饰/列别名列表和新增持久 DUAL 视图明确拒绝；旧持久 SQL 继续原关系解释，不升级格式。54 组固定 MO parser 加 VALUE_SCAN 判定/Rust 原型/生产 SQL 一致，20 项 Rust 与 1 项普通/预处理真实客户端、库 Clippy/build/fmt/inventory 通过。无新依赖、ABI、权限策略或格式变化，未部署/触碰现有 MO 容器。

只有本次 27 文件子范围通过。上轮 CONV 大文件、BIN、FIND_IN_SET、REGEXP_REPLACE 四份失败未在本候选重跑，旧 29 文件合范围和其他历史失败阶段仍未通过；不改 case/result/tester/wire 或忽略分类。CRC32 仅在旧 `66237924…` 新增基线 **39/29/0/0**：25 处缺函数、行 60 JSON 转换、行 84 `@a` 被当作列、行 81/87 是 UPDATE 行 78 失败后的级联；本轮未实现、未在最终候选重跑，不计入当前通过数。字符串整块仍未通过。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 元数据未核。

Confirmed（有界 CONV 与 EMPTY 原文件子范围，`66237924…`）：同一候选串行回放 **29** 份未改官方原文件，严格完整 **25**、失败 **4**；文件内共 **27** 条上游忽略，异常/infra 为 0。`function/func_other_conv.test` 从本轮已交付基线 `d7698037…` 的 **6/21/0/0** 转为 **27/0/0/0**；`function/func_string_empty.test` 基线与最终均为 **11/0/0/0**，仅新增原文件验收、未重做 EMPTY。新增严格完整验收 **2 份，均在原 34 外**；既有 23 份保持，不计新增。原 34 仍仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 980 份未执行，重叠不加总。[逐文件、固定源码与审计](mo-regression.md#2026-11-14-conv-与-empty-子范围验收)。

用户可见变化：新增 CONV 的 2–36 进制常量 INT64 子集；文本完整解析，负整数 UINT64 补码、小写输出，数值输入忽略来源进制，有限且在 INT64 内的 FLOAT/DOUBLE 向零截断。1,805 组 Go/标准库原型/最终生产 SQL 对照一致，60 条固定匹配器、40 处固定 tester 反射、19 项不同 Rust、11 项普通/预处理客户端及库 Clippy/build/fmt/inventory 通过。4 MiB 输入、64 字节结果缓冲；无新依赖、权限、ABI、格式或部署变化。DECIMAL（包括非科学计数小数字面量）/BOOL/日期/JSON 等来源、越界浮点、函数/变量/列进制、未类型化进制参数与新持久视图明确拒绝；完整 wire 未核。

保留失败：`func_conv.sql` **7/39/27/0**（39 处值正确但旧完整表头 precision 65 与默认 VARCHAR 显示 -1 冲突，行 193 另含 id/hex_value 旧列宽）；BIN **33/1/0/0**（行 44 旧期望标签尾空格及 VARCHAR，对实际正确标签与 INT32）；FIND_IN_SET **29/7/0/0**（两处命名主键拒绝、五处级联）；REGEXP_REPLACE **46/2/0/0**（既有两处期望标签尾空格）。不改 case/result/tester/wire，不变更忽略分类，不扩主键/分组类型为共同前置。仅 CONV other-file 与 EMPTY 子范围通过，29 文件合范围、历史失败整组和字符串整块均未验收。按要求未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；首轮新测试误将 VARCHAR 直接 SUM 的失败及两次诊断断言修正已入审计。

Confirmed（有界 AES 子范围，`d7698037…`）：同一候选串行回放 **24** 份未改官方原文件，严格完整 **23**、失败 **1**，忽略/异常/infra 为 0。`function/func_string_aes.test` 从本次已交付基线 `d16b168a…` 的 **6/26/0/0** 转为 **32/0/0/0**，新增严格完整通过 **1 份，在原 34 外**；既有 22 份直接回归保持，不计新增。REGEXP_REPLACE **46/2/0/0** 原行 1/4 的正确标签与旧 result 尾空格冲突保持失败。仅 AES 子范围通过，24 文件合范围、此前 INSTR/REPLACE 的 23 文件合范围及字符串整块仍未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 985 份未执行，重叠不加总。[逐文件、源码与实验](mo-regression.md#2026-11-14-aes_encrypt--aes_decrypt-子范围验收)。

用户可见变化：新增 AES_ENCRYPT/AES_DECRYPT，均返回 BLOB；默认 AES-128-ECB、另支持 AES-256-CBC 及会话级模式设置/读取，保留 XOR folding、PKCS7、NULL/IV 和固定 MO 全消息 unpadding 规则。1,410 组固定 Go/RustCrypto 原型/生产 SQL 字节对照一致，210 条匹配器记录、19 项不同 Rust 窄测、10 项普通/预处理客户端及库 Clippy/build/fmt/inventory 通过。新增锁定 cbc/ecb 两项纯内存模式依赖，不加 block-padding 传递包；各输入/密钥/IV/输出限 4 MiB，每 64 KiB 检查取消。GLOBAL 模式访问、复杂/参数化 SET、JSON/未接入转换及新增持久视图明确拒绝；其他模式返回 NULL，空模式用默认。无认证、ABI、格式或部署变化；完整 wire 未核。

官方输入、tester、比较器和 wire 未改。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。首次原型 fetch 缺 main target、Go driver 未使用 import 和产品调用方 Option 类型误读均已修正；编译日志保留，Go 首次错误日志被成功运行覆盖，仅保留审计中的已观察错误说明。FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 未重跑、不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（REGEXP_INSTR 子范围，`d16b168a…`）：同一候选串行回放 **23** 份未改官方原文件，严格完整 **22**、失败 **1**，忽略/异常/infra 为 0。REGEXP_INSTR 从本次实跑基线 `2c108c49…` 的 66/35/0/0 转为 **101/0/0/0**，新增严格完整通过 **1 份，在原 34 外**；其余 21 份直接回归保持，不计新增。REGEXP_REPLACE 为 **46/2/0/0**，仍失败，23 文件整组与字符串整块未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 986 份未执行，重叠不加总。[逐文件、源码和实验](mo-regression.md#2026-11-14-regexp_instr--regexp_replace-子范围验收)。

用户可见变化：新增有界 REGEXP_INSTR 和 REGEXP_REPLACE，复用现有正则/类型转换 owner、预算及取消，无新依赖、ABI、格式或部署。INSTR 保留字节位置、INT64 结果和 INT8 返回选项；REPLACE 保留字面 replacement 和固定 MO 的区间重匹配。440 组输入中 863 次支持内操作与固定 Go/原型/生产 SQL 一致，16 次显式边界及 1 次源码负选项 panic 在本地明确拒绝；546 条匹配器记录、18 项 Rust、9 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过。INSTR 负选项、切开 UTF-8 的位置、已有不支持正则语法/转换及新增持久视图仍拒绝；完整 wire 未核。

REGEXP_REPLACE 原行 1/4 的值正确，固定 tester 读取的原 result 表头为 `Result `（尾空格），SQL 别名和实际表头为 `Result`。固定 parser、alias 到协议路径及 tester 反射实验已确认；fullMetaInfo=false，只改精度仍被拒绝，仅消除标签差异便匹配，所以首次将失败归因于精度 0/-1 的解释已被 Refuted。保留两处失败，不改 official/tester/wire，不改记 upstream-ignore。初次新增 Rust 断言两处有误（类型名、词边界手算值），修正断言后通过，未改产品输出；初版实验比较器错误地比较错误返回的零值，修正后对照无差异。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器。既有 FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 未重跑、不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（REGEXP_LIKE / REGEXP_SUBSTR 子范围，`2c108c49…`）：同一候选仅串行回放 **21** 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。两份新原文件由已交付基线 `1183ddc4…` 的 45/15/0/0、35/17/0/0 转为 **60/0/0/0、52/0/0/0**，新增严格完整通过 **2 份，均在原 34 外**；其余 19 份回归保持，不计新增。仅本次子范围通过，字符串整块及历史失败阶段仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 988 份未执行，重叠不加总。[逐文件、源码和实验](mo-regression.md#2026-11-14-regexp_like--regexp_substr-子范围验收)。

用户可见变化：新增有界正则谓词和提取，固定 MO 的 i/c/m/n、NULL、左优先/空匹配及字节位置规则；返回 BOOL / VARCHAR。复用已锁定 regex，引入现有传递包 regex-syntax 的直接依赖以检查 AST，不增加包版本。1,170 组代码实验中 932 组支持范围内原型/生产 SQL 与固定 MO 一致，238 组超范围明确拒绝（部分先返回已核准位置错误）；294 条固定匹配器记录、40 项不同 Rust 窄测（其中 4 项在最终源码再次通过）、8 项真实客户端普通/预处理窄测及库 Clippy/build/fmt/inventory 通过。Unicode property、非 ASCII 折叠、非 UTF-8 字节/字节中间位置、部分差异语法/转换及新持久视图仍拒绝；不是完整 RE2 或完整转换兼容。缓存、编译/输入/累计工作预算及取消有界。无 ABI、格式、认证或部署变化；官方输入/tester/wire 未改。

首次官方回放在候选启动、SQL 尚未执行时中止，summary 为 blocked；同二进制独立启动探针通过后以新 label 重跑，最终 21 份均通过。首次启动原因 Unverified（空日志、旧 runner 未记录子进程 exit code），保留证据、不把重试前中止记为通过。初次编译类型别名冲突、元数据测试断言及两条 Clippy 告警均已修正，日志保留。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。既有 FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 本次未重跑，状态保留。

以下为各自历史候选，不覆盖本次验收。

Confirmed（UUID 校验与字节转换子范围，`1183ddc4…`）：同一候选仅串行回放 **19** 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。`function/func_string_uuid2.test` 从本次已交付基线 `a0215a94…` 的 `4/57/0/0` 转为 `61/0/0/0`，新增完整通过 **1 份，在原 34 外**；其余 18 份回归保持，不计新增。仅本次子范围通过，历史失败阶段和字符串整块仍未通过。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 990 份未执行，重叠不加总。[逐文件、固定源码和代码实验](mo-regression.md#2026-11-14-uuid-校验与字节转换子范围验收)。

用户可见变化：新增 IS_UUID、UUID_TO_BIN、BIN_TO_UUID；严格格式校验、固定时间段交换/逆变换、非零小数/精确 DECIMAL 标志及 NULL 优先级按固定 MO。返回 BOOL/默认 VARBINARY/默认 VARCHAR，保留既有 wire 映射和原字节，源码诊断核准后实施。730 组解析/交换对照、18 组标志实验（15 匹配、3 明确未实现）及 105 条匹配器记录完成；最终 36 项 Rust、7 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过，385 份构建输入及官方输入/tester 不变。十六进制/分隔符浮点标志文本、JSON/未接入转换和新增持久函数视图仍拒绝，4 MiB 解析输入上限；无新依赖、认证、ABI、格式或部署。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器；完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（ENCODE / DECODE 子范围，`a0215a94…`）：`function/func_decode_encode.sql` 从本次已交付基线的 `0/13/0/0` 转为 `13/0/0/0`，新增严格完整通过 **1 份，在原 34 外**。最终同一候选仅串行执行 18 份原文件，其余 17 份回归保持，无失败、忽略、异常或 infra；不跨候选加总。原 34 仅执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 991 份未执行，重叠不加总。仅本次子范围通过，不提升历史五/六/11/14 文件阶段或字符串整块。[逐文件、源码与代码实验](mo-regression.md#2026-11-14-encode--decode-子范围验收)。

ENCODE/DECODE 已非整体未实现：固定 AES-256-CTR 行逻辑与 RustCrypto 的 93 组对照、输入/密钥 84 条匹配器实验通过；保留 BLOB/VARCHAR、NULL、原始字节和固定无认证标签语义。输入/密钥各限 4 MiB，JSON、未接入转换和新增持久函数视图仍拒绝；不宣称完整转换/字符集/协议兼容。最终 44 项 Rust、6 项普通/预处理客户端窄测及库 Clippy/build/fmt/inventory 通过，首次新增边界断言失败修正后通过、日志保留。仅增加锁定 RustCrypto aes/ctr 和 cipher/inout，无认证、ABI、格式或部署变化。未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核；FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 本次未重跑，状态保留。

以下为各自历史候选，不覆盖本次验收。

Confirmed（SOUNDEX 子范围，`b320b9a9…`）：新增 SOUNDEX 原文件严格完整通过 `21/0/0/0`，本次已交付候选实跑基线为 `6/15/0/0`；新增 **1 份，在原 34 外**。最终同一候选只串行回放 17 份原文件，其余 16 份直接回归保持，全部无失败、忽略、异常或 infra。仅本次子范围通过，不提升历史五/六/11/14 文件整组或字符串整块。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行；全部其余 992 份未在最终候选执行，重叠不加总。[逐文件、源码与代码实验](mo-regression.md#2026-11-14-soundex-子范围验收)。

SOUNDEX 已非整体未实现：固定 MO 源码对照 301 组非 NULL 结果及 21 来源匹配器实验完成，复用现有 Unicode 简单大写/类型化字符串，保持固定四字符和原始字节规则。JSON、未接入转换、新增持久函数视图仍拒绝，4 MiB 输入限制不代表完整字符集/转换兼容。40 项 Rust、5 项普通/预处理真实客户端窄测及库 Clippy/build/fmt/inventory 通过；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核。无新依赖、ABI、格式或部署变化；FIELD/HEX/REPEAT/RTRIM/SUBSTRING/SPACE/LIKE/INSERT with function/TEXT 本次未重跑，状态保留。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字符串摘要子范围）：同一 `302c8fb1…` 严格串行回放 16 份未改官方原文件，全部严格完整通过，无失败、忽略、异常或 infra。新增 MD5 `19/0/0/0`、SHA/SHA1 `28/0/0/0`、SHA2 `12/0/0/0` 三份，**均在原 34 外**；十三份既有文件回归保持，不计新增。仅本次子范围通过，历史五/六/11/14 文件整组及字符串整块仍未通过。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份及全部其余 993 份未在最终候选执行，重叠不加总。[逐文件与源码实验](mo-regression.md#2026-11-14-字符串摘要子范围验收)。

用户可见变化：类型化值与原始二进制字节可计算 MD5、SHA/SHA1、SHA2，返回小写十六进制 VARCHAR；保留 DECIMAL scale、NULL、SHA2 家族/非法位数规则。新增锁定 RustCrypto md-5/sha2 依赖，复用现有 sha1/digest，MIT OR Apache-2.0，NOTICE 已更新；无认证、ABI、格式或部署变化。4 MiB 单次输入上限，未接入的位数类型转换及新增持久函数视图仍拒绝。81 组摘要实验、80 条匹配器记录完成；最终 32 项 Rust、4 项普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过，379 份构建输入与官方输入/tester 不变。首次新增测试类型名断言修正后通过，日志保留；未跑 make check、1009、历史守护、全仓 Go race/vet 或旧读取器，完整 wire 未核，既有失败范围本次不提升。

以下为各自历史候选，不覆盖本次验收。

Confirmed（字符串选择与位集合，`6d71bb82…`）：ELT、MAKE_SET、EXPORT_SET 三份原文件新增严格完整通过，**均在原 34 外**；同一候选只串行回放 14 份，严格完整 13、失败 1，无忽略、异常或 infra。既有十份直接回归保持，不计新增；原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份及全部其余 995 份未在最终候选执行，重叠不加总。三函数子范围通过，FIELD、14 文件整组和字符串整块仍未通过，不提高历史五/六/11 文件阶段。[逐文件、源码和代码实验](mo-regression.md#2026-11-14-字符串选择与位集合子范围验收)。

FIELD `61/15/0/0`：行 11/12 的单列原值正确，固定 tester 读原 result 时把表头 CR 转 LF，原解析器/比较器反射确认，仍保留 failed，不改 official/tester/wire 或 ignored。行 87/92 的 CHAR 主键、130/135 的 DOUBLE 主键建表拒绝是跨能力缺口，另 9 处为少表级联，不当独立缺陷；本次不扩主键前置。四函数不再整体未实现，DECIMAL 位掩码、非有限/越界浮点位掩码和未接入二进制数值转换、新增持久视图继续拒绝。完整 wire 未核；历史 HEX/UNHEX、REPEAT/RTRIM、SUBSTRING、SPACE、LIKE、INSERT with function 和 TEXT 本次未重跑，状态保留。最终 28 项 Rust 与普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过；未跑 make check、1009 或历史守护，无依赖/ABI/格式/部署变化。

以下为各自历史候选。

Confirmed（字节转换子范围，`3b52375a…`）：ASCII、ORD、CHAR、UNHEX 四份官方原文件新增严格完整通过，**均在原 34 外**；上一轮六份直接相关文件保持，不计新增。同一候选仅串行回放 11 份，严格完整 10、失败 1，无忽略、异常或 infra。原 34 只执行 FORMAT/LENGTH/REPLACE、新增 0、另 31 份未执行，全部其余 998 份未在最终候选执行，不与旧候选或重叠范围加总。四函数子范围通过，11 文件整组、此前五/六文件阶段及字符串整块仍不通过。[逐文件与代码实验](mo-regression.md#2026-11-14-字符串字节转换子范围验收)。

HEX/UNHEX `138/1/0/0` 唯一剩余失败为原行 80：固定 tester 将单列表头四空格误拆成两列，原值正确；原解析器反射实验确认 expected width=2、实际 width=1，保留 failed，不改工具/expected/wire、不登记为 upstream-ignore。四函数字节转换已非整体未实现，CHAR 的二进制到数值等未接入转换、新增持久函数视图仍拒绝，完整转换/字符集/wire 仍有边界。本次未重跑历史 REPEAT/RTRIM/SUBSTRING/SPACE、LIKE、INSERT with function、TEXT 失败范围，不提高其状态。27 项 Rust 和普通/预处理客户端窄测、库 Clippy/build/fmt/inventory 通过；未跑 make check、1009 或历史守护，无新依赖、ABI、格式或部署。

以下为各自历史候选。

Confirmed（字符串编辑子范围，`4e23b53f…`）：QUOTE、STRCMP、INSERT 三份官方原文件新增严格完整通过，**均在原 34 之外**；FORMAT/LENGTH/REPLACE 三份保持严格通过，不计新增。同一候选只串行执行上述六份，原 34 新增 0、另 31 份未执行，其余 1003 份未在最终候选执行；无忽略、异常或 infra。三函数子范围通过，不提升此前五/六文件或字符串整块状态。[逐文件及代码实验](mo-regression.md#2026-11-14-字符串编辑函数子范围验收)。

本次先在 `7986f924…` 复现 `dtype/text.test` 96/7/0/0、`dtype/text_1.sql` 231/37/0/0，涉及分页/UPDATE LIMIT、文本算术、TEXT 元数据/主键、CHAR/TIMESTAMP 转换及 UNION；本次不扩为这些共同前置，未在最终候选重跑。QUOTE/STRCMP/INSERT 已不再是整体未实现；完整转换/字符集/协议、持久函数视图仍不宣称完成。保留既有 LIKE/INSERT with function 失败、REPEAT/RTRIM tester 表头拆列、SUBSTRING BLOB/旧 VARCHAR 预期冲突和 SPACE 忽略的历史状态，本次未重跑。未跑 make check、1009 或历史守护，无部署或格式变化。

以下为各自历史候选。

Confirmed（本次五文件，`7986f924…`）：FORMAT/LENGTH/REPLACE 严格完整通过 3 份，均为已通过范围的当前核实，新增完整通过 **0**；LIKE operator `156/4/0/0`、INSERT with function `40/9/0/0` 仍失败。数值 LIKE 两处、OCT NULL 及其少行级联、CHAR 错误截断导致的多行差异已消除，不计为完整文件通过。原 34 另 29 份未执行，不与 c97 六文件或 f9 十文件加总；五文件、原六文件及字符串整块均未通过。[本次逐文件、源码和实验](mo-regression.md#2026-11-14-数值-likeoct-null-及-char-写入边界定向核查)。

本次剩余：LIKE 原行 195/203 派生表连接、231 TEXT 宽度、237 变量 WHERE（真实版本身份也不同）；INSERT 原行 34 常量转换诊断、55 UNIX_TIMESTAMP、56 DATE_ADD 语法、57 少行级联、87 FLOAT(M,D)/DOUBLE(M,D) 及 88/89/90/95 四处级联。级联不另算能力缺口。LIKE 辅助文件 `function/func_like.test` 只在 c97 实跑为 40/8/0/0，不在原 34，旧标签/类型预期和 JSON 函数缺口未实施修复，也未在当前候选重跑。常量错误含大量空格的旧 expected 也被 tester 分成多列，仍保留 failed；不改诊断、wire、tester 或忽略状态凑过。TEXT 大宽度转换特殊路径、完整协议及既有 REPEAT/RTRIM/SUBSTRING/SPACE 差异继续登记，本轮不扩成无限共同依赖。

以下六文件及更早条目均为各自历史候选。

Confirmed（指定六文件当前候选）：同一 `c97b8827…` 上 FORMAT `219/0/0/0`、LENGTH `55/0/0/0` 严格完整通过；REPEAT `107/1/0/0`、RTRIM/LTRIM `152/2/0/0`、SUBSTRING `255/4/0/0` 仍失败，SPACE `55/0/2/0` 含忽略。IN 两处投影类型/标签已修，SUBSTRING 不算通过。严格完整通过 **2 份**，相对本轮起点 3fa 新增 FORMAT **1 份**；原 34 另 28 份未跑，不加总历史。三处 tester 拆列与四处 BLOB/旧 VARCHAR 预期冲突已用固定源码、反射实验和实际回放核准，保留 failed，不改为 ignored。六文件阶段与字符串整块未通过。19 项字符串窄测、库 Clippy、构建、fmt、inventory 通过，未跑 make check/1009；完整 wire 元数据未核。直接 IN 投影 BOOL，持久视图/嵌套表达式保留原有类型契约；无新依赖、ABI、格式或部署。[当前逐文件、实验和边界](mo-regression.md#2026-11-14-in-投影修正及指定六文件定向核查)。

以下为历史候选记录，不覆盖本次验收。

Confirmed（FORMAT 有界子范围）：同一 `be039156…` 上 FORMAT `219/0/0/0`、LENGTH `55/0/0/0` 均严格完整通过，无忽略、异常或 infra；相对已提交上一候选 `3fa16f8b…`，新增 FORMAT **1 份**。原 34 另 32 份及历史守护未跑，不与 f9 十文件加总；字符串整块仍未验收。9 项窄测、库 Clippy、构建、fmt、inventory 通过，未跑 make check 或 1009。七组固定 MO/std 数学实验、文本转换和三处诊断均有源码及实际结果。默认 scale 之外的舍入、DECIMAL 舍入、BOOL/二进制数学、非有限结果和新增持久视图仍拒绝，无依赖/ABI/格式或部署变动；完整 wire 元数据未核。REPEAT、RTRIM/LTRIM、SPACE、SUBSTRING 待当前候选复现。[本次逐文件及实验](mo-regression.md#2026-11-14-format-数学组合子范围验收)。

Confirmed（有界接续）：最终 `3fa16f8b…` 仅实跑 LENGTH `55/0/0/0`（本次新增严格完整通过 **1**，原 34 内）及 FORMAT `207/12/0/0`（仍失败）；原 34 另 32 份未执行。LENGTH 子范围通过，字符串整块未通过；不与 `f9e8c78` 已推送的 bbd 十文件或历史守护相加。前一 `7b9d2722…` 的 SUBSTRING `253/6/0/0` 仍失败，最终未重跑。35 项前一候选窄测及 BIGINT 改动后 20 项窄测分别通过，不相加；最终 Clippy、构建和 inventory 通过，不跑 `make check` 或 1009。

当前有界关键缺口：FORMAT 的 8 处数学依赖、1 处文本 MOD 转换、3 处拒绝诊断差异；SUBSTRING 的 2 处 IN BOOL/表头与 4 处 BLOB 返回类型的旧预期冲突（在 7b 上观察）。REPEAT 1、RTRIM/LTRIM 2 处 tester 拆列失败及 SPACE 2 条忽略在 bbd 六文件基线重现，最终候选未重跑，不改 ignored 状态、不计完整通过。上述每处保留具体 SQL/源码 owner/实际输出；不为消除它们改原 case/result、wire 类型或比较器，也不以总缺口清单扩展本轮范围。[定向结果及源码证据](mo-regression.md#2026-11-14-length-子范围及-formatsubstring-定向接续)。

Confirmed（十文件子范围）：同一 `bbd67008…` 上本轮统一重跑原 34 中指定十份官方原文件，**10 份严格完整通过**、0 失败、0 忽略、0 异常、0 infra，另 24 份未执行，不与历史候选相加。通过范围按当前授权收口提交推送；其余字符串文件、完整字符串能力和 MO 替代均未完成。下一批限定为 LENGTH、REPEAT、RTRIM/LTRIM、SPACE、FORMAT、SUBSTRING，先在当前候选复现再按 MO 源码修复；tester 表头拆列失败单独归因并保留失败，不阻挡十文件子范围交付，不扩展到外键/CTE/窗口/几何。本轮未重跑全仓门禁、历史守护或 1009，沿用构建输入完全相同的已有门禁。[统一验收证据](mo-regression.md#2026-11-14-字符串十文件子范围统一验收)。下文均为历史阶段记录。

Confirmed：最新未提交冻结 `bbd67008…` 的 SPLIT_PART 102/0/0/0、预处理事务 101/0/0/0 两份原文件均严格完整通过，实际 d5f 基线亦均通过，无忽略、异常或基础设施错误。原 34 本轮只执行 SPLIT_PART、新增严格完整通过 **0**，另 33 份未执行；预处理事务不在原范围内。其余全部 1007 份及历史守护未跑，不加总历史候选。两文件子阶段通过，字符串整块仍未验收，未提交推送、未跑全量。一次集中 `make check` 通过（Rust 433 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复通过），368 份构建输入一致，359 个代码文件、82261 行。旧读取器条件项单独执行 0 项，完整 wire 元数据未核验。[逐文件、基线及失败日志](mo-regression.md#2026-11-14-字符串-dml-准备期绑定共同依赖定向验收)。

准备期绑定已有支持范围内的目标/schema、WHERE、UPDATE 赋值和 INSERT VALUES 字符串目标转换检查，SQL/协议入口共用 Rust owner；不能再将该子集整体列为未实现。完整参数类型推导仍缺失（准备使用 NULL 替换），非字符串完整赋值转换和其它未支持 DML 仍受限；两份回归原文件不覆盖所有非法 PREPARE 语义。TEXT 列与字面量类型区别、完整转换/隐式重载、字符集、完整协议元数据、DECIMAL256/除法/取余及混合算术、普通直接字面量类型推导，外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE 和完整主键等缺口保留。动态 UTC 精度与新增表达式持久视图仍拒绝。无新依赖、ABI、格式或部署；RTRIM/LTRIM、REPEAT 的 tester 拆列历史失败未重跑、未改忽略状态。历史守护严格 42、含忽略 3 本轮未执行。以下 d5f 与更早记录均为历史证据，不覆盖当前候选。

Confirmed（历史）：未提交冻结 `d5f0c1a7…` 仅串行回放 CONCAT_WS 原文件，53/0/0/0 严格完整通过，无忽略、异常或基础设施错误；实际 e202 基线为 46/7/0/0，原 34 新增严格完整通过 1 份，另 33 份、全部其余 1008 份及历史守护未执行，不加总旧结果。单文件子阶段通过，字符串整块仍未验收，未提交推送、未跑全量。`make check` 返回 0（Rust 428 通过、0 失败、46 条件忽略；Go race/vet、真实客户端及恢复通过），366 份构建输入与官方回放一致，357 个代码文件、81843 行。旧读取器条件项单独执行 0 项，完整协议元数据未核验。[逐文件、基线及失败日志](mo-regression.md#2026-11-13-字符串组合共同依赖定向验收)。

本次补入 ANY_VALUE、分组校验及通用列名诊断、DECIMAL64/128 精确加减乘、语句内稳定的 UTC_TIMESTAMP(0–6)，无新依赖、ABI 或持久格式（仍 ABI 14/v63）。DECIMAL256、除法/取余、完整混合转换、普通直接字面量类型、动态 UTC 精度和新增表达式持久视图仍受限。TEXT、完整转换/预绑定、字符集、完整协议元数据，以及外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、完整主键/类型转换和类型化参数等关键缺口保留。RTRIM/LTRIM、REPEAT 的历史 tester 拆列失败本轮未重跑、未改 upstream-ignore；历史守护仍为此前核准的严格 42、含忽略 3，本轮未跑。以下 e202 与更早记录均是历史候选证据，不覆盖当前二进制。

Confirmed（历史）：未提交冻结候选 `e202c722…` 的两份直接原文件均严格完整通过：SUBSTR 89/0/0/0、MID 91/0/0/0，无忽略、异常或基础设施错误。相对实际执行过的 `eda52db9…`（SUBSTR 85/4、MID 91/0），新增严格完整通过 SUBSTR 1 份，MID 保持；两份均在原 34 目标内，另 32 份、全部其余 1007 份及历史守护未执行，不加总旧候选或重叠范围。两文件子阶段通过，字符串整块仍未验收、未提交推送、未启动 1009 全量。集中 `make check` 通过（Rust 424 通过、0 失败、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复检查通过），364 份构建输入与官方回放一致。本轮未单独补跑旧读取器条件项，完整协议元数据仍未核验。[逐文件与冻结证据](mo-regression.md#2026-11-13-字符串切片及绑定共同依赖定向验收)。

本组补入切片 CHAR/BLOB 重载、精确位置转换，以及表达式缺列诊断和单表/聚合/JOIN/派生表未命名投影的通用外层括号规则，复用现有 bind、numeric_cast 和字符串 owner，无新依赖、ABI 或持久格式（仍 ABI 14/v63）。TEXT 三参数结果类型仍与未类型化字面量混用，UPDATE PREPARE 仍延后绑定表达式；完整转换/隐式重载、字符集、完整协议元数据、DECIMAL 中间计算/类型化参数、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE 和完整主键等缺口保留。新增持久切片视图仍拒绝。RTRIM/LTRIM、REPEAT 的 tester 表头拆列历史失败未在新候选重跑，保留原失败记录，未改原 case/result、比较器或 upstream-ignore 状态。

Confirmed（历史）：未提交冻结候选 `8ae8fcf6…` 已补入精确 DECIMAL CAST、整数/等长二进制 AND/OR/XOR 及 DATE 诊断去空白，无新依赖、ABI 或持久格式（沿用 ABI 14/v63）。`make check` 通过（Rust 420 通过、46 条件忽略；Go race/vet、普通/预处理真实客户端及恢复通过），本轮未单独执行旧读取器条件项。只串行回放两份未改官方原文件：REVERSE 79/0/0/0 保持严格完整通过，RTRIM/LTRIM 152/2/0/0 仍失败；无忽略、异常或基础设施错误。原 34 本轮新增严格完整通过 **0**，另 32 份、全部其余 1007 份及历史守护未执行，不加总旧结果。剩余第 173、174 行为固定 tester 表头拆列，仍记失败；旧特殊字符标签跳过及旧错误文本被解析为零行表的比较盲区也已独立复现，匹配数不能证明完整元数据或旧拒绝行为一致。两文件阶段和字符串整块仍未通过验收，未提交推送、未启动全量。FLOAT/DOUBLE 到 DECIMAL、完整转换/隐式重载、字符集、完整协议元数据、位聚合、通用 DECIMAL 中间计算/类型化参数，以及外键及级联、CTE、持久 JOIN 视图、LOAD_FILE、完整主键等缺口保留。[当前逐文件、比较盲区与冻结证据](mo-regression.md#2026-11-13-字符串数值转换及位运算共同依赖定向验收)。以下 `0ea7413d…` 等均为各自历史冻结结果，不覆盖当前候选；历史 45 份 passed 守护中严格 42、含忽略 3 本轮均未重跑。

Confirmed（历史）：未提交冻结 `0ea7413d…` 的两份直接原文件中，REVERSE 79/0/0/0，新增严格完整通过 1 份；RTRIM/LTRIM 147/7/0/0，仍失败；无上游忽略、异常或基础设施错误。两份均属原 34，另 32 份、全部其余 1007 份及历史守护未执行，不与旧候选加总。工程检查通过（Rust 417 通过、46 条件忽略；Go race/vet、真实客户端及恢复通过），Unicode 名称及 v63 原子门禁的故障恢复、真实 v62 拒读四场景通过。两文件阶段和字符串整块仍未验收通过，未提交推送、未跑全量。当前剩余 7 处为 DECIMAL CAST 2、位运算/旧诊断 2、非法日期错误空白 1、固定 tester 表头误拆列 2；后者独立复现且仍记失败，未改原文件、产品标签或比较器。完整转换、字符集、完整协议元数据、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、完整主键、DECIMAL 中间计算与类型化参数等缺口继续保留。[当前逐文件与边界](mo-regression.md#2026-11-13-unicode-名称共同依赖定向验收)。以下 e62c97ac 等均为历史冻结证据，不覆盖当前候选。

Confirmed：未提交冻结候选 `e62c97ac…` 的四份直接官方原文件均严格完整通过：REPLACE 119/0/0/0、INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0，无忽略、异常或基础设施错误。原 34 目标实际执行三份、新增严格完整通过 REPLACE 1 份，另 31 份未执行；LOCATE 在范围外。其余全部 1005 份及历史守护未重跑，不与旧候选或重叠范围加总。四文件子阶段通过，字符串整块仍未验收、未提交推送、未启动 1009 全量。工程门禁通过（Rust 409 通过、45 条件忽略；Go race/vet、真实客户端及恢复通过），真实 v61 读取器拒读 v62 已单独通过；其余旧读取器条件项未逐一补跑，完整协议元数据仍未核验。[逐文件与冻结证据](mo-regression.md#2026-11-13-replace-目录与时间提取共同依赖定向验收)。 本组实现持久列注释及 v62 读取门禁、分来源 EXTRACT、文本除法/DIV，以及列依赖 UPDATE/显式投影 INSERT SELECT 的文本超长诊断。现有检查、常量与直接 VALUES 路径及失败原子性保持，无新增依赖或 ABI。完整转换、字符集、完整协议元数据、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、完整主键、DECIMAL 中间计算与类型化参数等关键缺口继续保留。

**Confirmed（临时表及解析共同依赖）：** 冻结候选 `61d323a6…` 的 INSTR 91/0/0/0、SUBSTRING_INDEX 97/0/0/0、LOCATE 95/0/0/0 均严格完整通过，无忽略、异常或基础设施错误。新增 LOCATE 在原 34 之外；原范围只执行两份，新增严格完整通过 0，另 32 份未执行。其余 1006 份及历史守护未重跑，不加总。三文件子阶段通过，字符串整块仍未验收、未提交推送、未启动全量。工程门禁通过（Rust 401 通过、44 条件忽略；Go race/vet、真实客户端和恢复通过），同归档关闭会话探针通过；旧读取器未补跑，完整协议元数据仍未核验。会话临时表已有私有内存存储、事务回滚、遮蔽、数据库删建代际及持久视图隔离子集，不能称临时表完整能力；临时 ALTER/TRUNCATE/后建索引/DROP TEMPORARY TABLE、CTAS、外键等仍拒绝。完整转换、字符集、协议、外键及级联、CTE、位聚合、持久 JOIN 视图、LOAD_FILE、主键和 DECIMAL 等关键缺口保留。[本候选验收](mo-regression.md#2026-11-13-会话临时表及解析共同依赖定向验收)；下列均为各自冻结历史。

**Confirmed（类型化字符串赋值共同依赖）：** 冻结候选 `9963233b…` 的 INSTR、SUBSTRING_INDEX 严格完整通过，LOCATE 82/13/0/0 仍失败（解析文案 1、临时表建表拒绝 1、级联 11）。原 34 仅执行两份，新增严格完整通过 SUBSTRING_INDEX 1 份，另 32 份未执行；LOCATE 在原范围外。其余 1006 份及历史守护未重跑，无忽略、异常或基础设施错误，不与旧结果加总；三文件阶段及整块仍未通过，未提交推送、未启动全量。类型化 VALUES/UPDATE/INSERT SELECT、文本默认值归一和 INSERT 列数/长度错误已有有限实现，无新 ABI/格式；工程门禁通过（Rust 393 通过、44 条件忽略），旧读取器未单独补跑。完整转换及通用错误、DECIMAL 中间运算和类型化参数、字符集与协议元数据、外键、CTE、临时表、位聚合、持久 JOIN 视图和 LOAD_FILE 等缺口保留。[本候选验收](mo-regression.md#2026-11-13-类型化字符串赋值共同依赖定向验收)；下文各候选均为冻结历史。

**Confirmed（字符串标量表达式共同依赖）：** 冻结候选 `0d5922df…` 三份直接官方原文件为 INSTR 91/0/0/0、SUBSTRING_INDEX 95/2/0/0、LOCATE 80/15/0/0（匹配/失败/忽略/异常）；严格完整通过 1 份、失败 2 份，无忽略、异常或基础设施错误。原 34 只执行两份，新增严格完整通过 INSTR 1 份，另 32 份未执行；LOCATE 在原范围之外。其余 1006 份及历史守护未重跑，不与前一搜索候选或重叠范围加总。三文件阶段及整块未通过，未提交推送、未启动全量。最终 `make check` 返回 0，Rust 389 通过、44 条件忽略，Go race/vet、真实客户端和恢复检查通过；旧读取器条件测试未单独重跑。`make inventory` 为 342 个代码文件、76657 行，逐文件行数、边界与无环检查通过。SUBSTRING_INDEX 剩余两处为 DML 错误文案；LOCATE 剩余两处 VARCHAR 超长文案、一处解析文案和临时表建表拒绝及十一处级联。独立标量子查询及 ISNULL 已有有限子集，相关查询及新持久视图仍拒绝，完整转换和协议元数据未对齐。[最新定向证据](mo-regression.md#2026-11-13-字符串标量表达式共同依赖定向验收)。

此前搜索冻结候选 `9286ae29…` 的工程门禁通过，六份定向原文件仅 EMPTY 严格完整通过（原 34 之外），另五份失败；原 34 执行三份、严格通过零份、另 31 份未执行。该结果不覆盖后续标量子查询与 ISNULL 接续；历史守护、全量未重跑，整块未交付。下文 SHA `35d38860…` 为更早冻结历史；外键、CTE、临时表、位聚合、持久 JOIN 视图、LOAD_FILE、完整转换、DECIMAL 中间运算及类型化参数、字符集和协议元数据等缺口仍在。

**Confirmed（此前字符串扩展字面量共同入口）：** 冻结候选 SHA `35d38860…` 仅串行运行 4 份直接相关官方原文件：严格完整通过 2 份、失败 2 份。其余 1005 份未执行，原 34 目标中另 32 份未执行；历史守护未重跑，不与旧候选或重叠范围加总。整块尚未验收通过，未提交推送、未启动 1009 全量。 二进制持久列不再列为未实现；完整转换、外键、位聚合、CTE、临时表、字符集与协议元数据仍是关键缺口。新数值入口和 DATE/TIME/TIMESTAMP 有限子集的证据见[本候选定向记录](mo-regression.md#2026-11-13-字符串扩展字面量共同入口定向验收)。

**Confirmed（此前冻结候选 SHA `473b4333…`，字符串扩展二进制列与表达式）：** 最终候选（SHA `473b4333…`）集中执行 6 份直接原文件：严格完整通过 2、失败 4，无忽略、异常或基础设施错误；其余 1003 份（含原 34 目标另 31 份）未执行，历史守护未重跑。整块未通过验收，未提交推送、未启动全量。 BINARY/VARBINARY/BLOB 持久列与 v61 门禁、字节组合、HEX、有效 UTF-8 LIKE 及 UINT64 长度结果赋值已实现有限子集，复用既有 owner，无新依赖。最终 `make check` 返回 0，Rust 377 通过、44 条件忽略，Go race/vet、真实客户端及恢复检查通过；真实 v60 读取器拒读 v61 单独通过，其余条件项未逐一补跑。 非 UTF-8 文本/LIKE、通用 DECIMAL、无符号算术、外键、CTE、位聚合、LOAD_FILE、完整转换及协议仍有缺口。[逐文件与限制](mo-regression.md#2026-11-13-字符串扩展二进制列与表达式定向验收)。

**Confirmed（此前未提交候选 SHA `6a29e56a…`）：** 字符串扩展共同依赖的三份直接原文件中，仅 LPAD/RPAD 新增严格完整通过 1 份；SPACE passed 含 2 条上游忽略，REPEAT 因固定 tester 将原表头的连续空格拆为两列而仍失败。该解析路径已独立复现，不能改原 case/result、忽略失败或算完整通过。阶段未全部通过，未提交推送；该旧候选其他 1006 份未执行，历史守护未重跑，未启动全量。二进制持久列、非 UTF-8 转换、通用 DECIMAL、完整日期转换、持久视图及协议元数据仍保留；见[定向证据](mo-regression.md#2026-11-13-字符串扩展共同依赖定向验收)。

**Confirmed（2026-11-13 接续验收）：** 字符串扩展有界实现及共同转换已通过工程门禁，原 45 份通过文件全部保持，但 34 份目标仍全部失败，**新增完整通过文件为 0**。范围内混合报告为 45/420/1/16/1（通过/失败/上游忽略/异常/未执行），无记录的基础设施错误；526 份未进入本轮范围，没有启动 1009 文件全量。二进制字符串、TINYTEXT/MEDIUMTEXT/LONGTEXT、TRIM/OCT/SPLIT_PART/GROUP_CONCAT、FROM_UNIXTIME/TO_DATE、部分表达式/赋值及协议元数据仍阻止原文件闭环，完整目标不变。复合 DECIMAL 和类型化 DECIMAL 参数、持久视图及表达式深度资源差异见 [ADR 0119](adr/0119-string-expansion.md)，精确口径见[接续验收](mo-regression.md#2026-11-13-字符串扩展接续验收)。

**Confirmed（2026-11-13）：** `LPAD`、`RPAD`、`REPEAT` 和 `SPACE` 已有有界子集；34 份目标原文件仍全部失败，旧版同夹具新增 195 次匹配、丢失 0 次，45 份通过项保持。阶段范围外 526 份未重跑；范围内尚有异常和清理连接错误，完整类型、持久视图及结果差异仍是缺口。见[阶段回归](mo-regression.md#2026-11-13-字符串填充与重复阶段回归)和 [ADR 0119](adr/0119-string-expansion.md)。

**Confirmed（2026-11-13）：** 日期时间字段提取最终二进制已取得 72 领域、1009 份官方原文件报告，234 份含异常文件隔离复跑后的混合口径为 **45 通过、952 失败、7 上游忽略、4 异常、1 未执行**；另有两份失败文件清理写事务冲突。混合结果不是跨领域端到端执行，完整状态与聚类见[全量回归](mo-regression.md#2026-11-13-日期时间字段提取二进制全量与隔离复跑)。函数、通用 SQL、表达式、约束和 ALTER 的拒绝覆盖不同依赖；几何、JSON、字符串、连接、权限及存储等目标均保留。

**Confirmed（2026-11-13）：** 日期时间字段提取已有有限子集；最终二进制的 33 份目标原文件为 3 通过、30 失败，此前 42 份通过项保持，目标同夹具新增 313 次匹配、丢失 0 次。目标文件无异常或基础设施错误，守护范围中的其他文件仍有异常或未执行项；这不是全量结果。完整日期时间转换、持久视图及元数据仍待对齐；TIME `HOUR` 的固定源码与隔离镜像行为不同，详见 [ADR 0118](adr/0118-temporal-components.md) 和[阶段回归](mo-regression.md#2026-11-13-日期时间字段提取阶段回归)。

**Confirmed（2026-11-13）：** 有限整数和浮点标量 `/`、`DIV`、`%`、`MOD` 及默认严格写入的除零行为已实现；精确十进制表达式、部分混合类型、动态 SQL 模式及持久视图仍有缺口。1009 份原文件的领域运行与 234 份异常文件隔离复跑的混合口径为 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，另有两份清理写冲突，既有 42 份通过项保持；混合结果不是跨领域端到端执行。45 份目标在同夹具新增 162 次匹配、丢失 0 次，均仍失败。详见 [ADR 0117](adr/0117-scalar-division.md) 和[全量回归](mo-regression.md#2026-11-13-标量除法二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** 数值 `CAST` 有[整数和浮点子集](adr/0116-numeric-cast.md)，支持部分字符串和数值来源及 SIGNED/UNSIGNED 别名。该二进制对 1009 份原文件均取得领域报告，并隔离复跑 234 份含异常文件；混合口径为 **42 通过、955 失败、7 上游忽略、4 异常、1 未执行**，另有两份清理写冲突，既有 42 份通过项保持。混合结果不是一次跨领域端到端运行，仍含异常语句；11 份声明系统身份的补跑均失败但异常为零。完整类型转换、浮点文本语法、持久视图和错误/元数据仍待对齐，详见[全量回归与聚类](mo-regression.md#2026-11-13-数值-cast-二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** 非相关整数 `generate_series` 通过既有查询及逐表权限路径支持有限 SELECT、JOIN 和 INSERT SELECT；10 万行、准备参数、极值和权限撤销有定向覆盖。1009 份官方原文件的混合口径为 42 通过、955 失败、7 上游忽略、4 异常、1 未执行；另有 2 份清理写冲突，之前 41 份通过项保持。同范围可比的 232 份文件新增 43 次匹配、丢失 10 次，丢失涉及数据准备成功后触发扫描及连接预算。[回归口径](mo-regression.md#2026-11-13-整数系列二进制全量与隔离复跑)。日期时间系列、相关 APPLY、其他表函数、通用 `CAST(... AS BIGINT)` 和大结果流式执行仍缺失，原 `function/table_func_generate_series.test` 仍有不一致；详见 [ADR 0115](adr/0115-integer-series.md)。

**Confirmed（2026-11-13）：** 大对象删表、删库、截表和删索引改用事务内范围清理，不再受原有行或索引键物化预算限制；redb 本身资源成本、取消边界及并发差异仍在。480 份相关或守护官方原文件中 41 通过、421 失败、1 上游忽略、16 异常、1 未执行，另有一份同步连接错误；此前 41 份通过项保持，529 份本阶段未选。`window/window.sql` 中此前丢失的两条删除重新匹配，两个事务插入文件未再出现删库清理错误但仍失败。详见 [ADR 0114](adr/0114-range-cleanup.md) 与[阶段回归](mo-regression.md#2026-11-13-事务范围清理阶段回归)。

**Confirmed（2026-11-13）：** 有界 `INSERT ... SELECT` 复用同一事务视图及目标写入、索引约束和来源鉴权；自读、空结果列数、预处理、权限撤销和失败原子性已有定向覆盖。CTE、UNION、表函数、IGNORE、冲突更新、完整类型转换和大结果 spill 仍待实现；4 MiB 来源结果预算及所测参考差异见 [ADR 0113](adr/0113-insert-select.md)。该版 1009 份官方原文件均有领域报告，234 份含异常文件隔离复跑后的混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），5 份另有基础设施错误，既有 41 份通过项保持。该口径不是跨领域端到端执行；同夹具可比的 153 份目标新增 258 次匹配、丢失 4 次，当时涉及删表和删库超过扫描预算、并发事务重试不同。删除路径后续调整见 [ADR 0114](adr/0114-range-cleanup.md)。详见[全量回归](mo-regression.md#2026-11-13-insert-select-二进制全量与隔离复跑)。

**Confirmed（2026-11-13）：** TIME 二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突，既有 41 份通过项保持。混合结果不是跨领域端到端执行；直接拒绝 INSERT 查询来源涉及 205 份文件，包含表函数等其他未实现的前置条件，不可按文件数推算收益。[逐文件与聚类](mo-regression.md#2026-11-13-time-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** TIME 列和协议已有有限子集；最终二进制的 114 份相关及守护原文件为 **41 通过、73 失败**，此前 41 份通过项保持，另 895 份未在该二进制上重跑，214 条异常集中于一份测试身份不匹配文件。空字符串结果和原 result 存在影响数据的差异，完整转换、函数、算术及协议仍有缺口；格式 v60 不可降级，见 [ADR 0112](adr/0112-time-columns.md) 和[阶段回归](mo-regression.md#2026-11-12-time-列阶段回归)。

**Confirmed（2026-11-12）：** 主键更新二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），3 份另有同步或清理错误，既有 41 份通过项保持。混合口径不是跨领域端到端执行；主键/自增更新及重复赋值共用拒绝仍涉及 9 份，无精度 `TIME` 拒绝涉及 36 份，原因可重叠或连锁，不能按文件数预测收益。[逐文件与聚类](mo-regression.md#2026-11-12-主键更新二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 非自增单列主键更新和从旧行计算赋值已有有限实现；主键、二级索引及事务故障恢复经过定向验证。121 份相关及守护原文件 **41 通过、80 失败**，此前 41 份通过项保持，其他 888 份本阶段未重跑；48 份目标在相同夹具下新增 177 次匹配、丢失 0 次。自增列更新、复合主键、外键、UPDATE JOIN、完整转换与错误等仍缺失；详见 [ADR 0111](adr/0111-primary-key-update.md) 和[阶段回归](mo-regression.md#2026-11-12-非自增单列主键更新阶段回归)。

**Confirmed（2026-11-12）：** 字符串截取二进制的 72 领域和 234 份异常文件隔离复跑覆盖 1009 份官方原文件；混合口径为 **41/956/7/4/1**（通过/失败/上游忽略/异常/未执行），另有 3 份同步或清理错误，且仍有异常语句。该混合口径不是跨领域端到端执行。直接拒绝主键/自增更新或重复赋值涉及 48 份文件，`TIME` 无精度类型拒绝涉及 36 份；类别混杂且可连锁，不可按文件数推算收益。[全量回归与聚类](mo-regression.md#2026-11-12-字符串截取二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 字符串截取及左右截取已有有界子集。95 份相关及守护原文件 **41 通过、54 失败**，此前 40 份通过项保持并新增一份通过；其他 914 份本阶段未重跑。23 份目标同夹具新增 193 次匹配、丢失 0 次，不能视为完整字符串功能对齐。DECIMAL 等转换、持久视图、字符集和部分元数据仍有缺口，详见 [ADR 0110](adr/0110-string-slices.md) 与[原 case 记录](mo-regression.md#2026-11-12-字符串截取阶段回归)。

**Confirmed（2026-11-12）：** `LTRIM`、`RTRIM`、`REVERSE`、`UPPER`/`LOWER` 及别名已有有界子集。92 份相关及守护原文件 **40 通过、52 失败**，此前 40 份通过项保持；其他 917 份本阶段未重跑。20 份目标同夹具新增 59 次匹配、丢失 0 次，不能视为完整字符串功能对齐。DECIMAL 等隐式转换、持久视图、字符集及部分元数据仍有缺口，详见 [ADR 0109](adr/0109-string-transformations.md) 和[原 case 记录](mo-regression.md#2026-11-12-字符串转换阶段回归)。

**Confirmed（2026-11-12）：** 删列与重命名二进制对 72 领域的 1009 份官方原文件均取得报告，并隔离复跑 234 份含异常文件。混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份清理写事务冲突与失败文件重叠；此前 40 份通过项保持。混合口径不是一次跨领域端到端运行。函数未实现涉及 333 份、表达式未实现 151 份，类别及连锁失败可重叠；详见[全量记录](mo-regression.md#2026-11-12-删列与重命名二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 单列删除与重命名已有有限实现，调整行、索引、自增槽位和嵌套通配视图。113 份相关及守护原文件 **40 通过、73 失败**；另 896 份本阶段未重跑，214 条异常源于一份文件的系统测试会话连接失败。41 份目标同夹具新增 147 次匹配、丢失 0 次，不能视为完整 ALTER 对齐。MODIFY/CHANGE、多列、外键、复合主键、完整视图依赖、大表在线变更及迁移回退仍是缺口，详见 [ADR 0108](adr/0108-alter-column-reshape.md) 和[原 case 记录](mo-regression.md#2026-11-12-删列与重命名阶段回归)。

**Confirmed（2026-11-12）：** 在自增列前加列后，计数器身份随 schema 保持稳定，不再因列位置变化而使实例停止；首次使用稳定槽位需升级至 v59，旧程序拒读，已由旧程序错误重排的 schema 不能自动推断修复。122 份相关及守护原文件为 **40 通过、82 失败**，此前 40 份通过项保持，其余 887 份本阶段未重跑；主口径含 417 条会话连接失败后的异常，三份声明系统身份的文件另行补跑后异常为零但仍失败。自增预分配、其他 ALTER 及迁移仍有缺口，具体风险和证据见 [ADR 0107](adr/0107-stable-sequence-columns.md) 与[阶段回归](mo-regression.md#2026-11-12-加列自增计数器阶段回归)。

**Confirmed（2026-11-12）：** 谓词子查询二进制已完成 72 领域、1009 份官方原文件报告及 234 份异常文件隔离复跑。混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写事务冲突；此前 40 份通过项保持。混合结果不是一次跨领域端到端运行，原 case/result 和资源摘要未变；完整状态、基础设施错误和共同根因见[全量记录](mo-regression.md#2026-11-12-谓词子查询二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 独立 `EXISTS`、`NOT EXISTS` 和单列 `IN`、`NOT IN` 谓词子查询有有限实现，相关及行值子查询、完整转换、写入和持久视图仍缺失。125 份相关及守护原文件为 **40 通过、85 失败**，此前 40 份通过项保持；66 条后续语句因三个原文件的租户连接失败而异常，另 884 份未在本阶段重跑。事务视图、逐对象鉴权、逻辑预算与差分见 [ADR 0106](adr/0106-independent-predicate-subqueries.md) 和[阶段回归](mo-regression.md#2026-11-12-独立谓词子查询阶段回归)。

**Confirmed（2026-11-12）：** `SHOW DATABASES` 和 `SHOW TABLES` 的 `LIKE`、有限 `WHERE` 与指定库已有子集；93 份相关及守护原文件为 **40 通过、53 失败**，此前 40 份通过项保持，其余 916 份未在本阶段重跑。`SHOW FULL TABLES`、完整目录元数据、参数化过滤、快照和发布订阅等仍缺失；参考、权限与资源边界见 [ADR 0105](adr/0105-show-catalog-filters.md)，详细口径见[阶段回归](mo-regression.md#2026-11-12-数据库与表目录过滤阶段回归)。

**Confirmed（2026-11-12）：** DISTINCT 二进制完成 72 领域、1009 份官方原文件的领域运行及 234 份含异常文件隔离复跑；混合口径 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），与文件状态重叠的基础设施错误为 3 份。补充隔离复跑显示其中一份连接超时不再出现，另一份清理写冲突仍存在；两份原文件均未通过。原输入及资源未变，既有 40 份通过项保持；混合口径不是一次跨领域端到端运行，详见[全量记录](mo-regression.md#2026-11-12-distinct-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 普通 `SELECT DISTINCT` 的有限标量去重已用于单表、普通表连接、聚合和单派生来源；147 份相关及守护原文件为 **40 通过、107 失败**，此前 40 份通过项保持，另 862 份未在本阶段重跑。214 条异常集中在一份文件的系统会话夹具，使用原文件声明的身份补跑后异常为零但仍失败；范围、资源上限、参考和剩余缺口见 [ADR 0104](adr/0104-select-distinct.md) 与[阶段回归](mo-regression.md#2026-11-12-select-distinct-阶段回归)。

**Confirmed（2026-11-12）：** 派生表二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 40 份通过项保持；混合口径不是一次跨领域端到端运行。详见[全量记录](mo-regression.md#2026-11-12-派生表二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 单个非 LATERAL 派生来源已有有界实现，支持嵌套、列别名、内层普通表连接、既有聚合和逐表鉴权；163 份相关及守护原文件为 **40 通过、123 失败**，此前 40 份通过项保持，其余 846 份未在该阶段选择中重跑。当时外层 JOIN、相关及表达式子查询、CTE、UNION、DISTINCT 和持久视图尚未实现；此后 DISTINCT 已补子集，物化预算和元数据差异见 [ADR 0103](adr/0103-derived-table-sources.md) 与[阶段回归](mo-regression.md#2026-11-12-派生表阶段回归)。

**Confirmed（2026-11-12）：** 条件表达式二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **40/957/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 38 份通过项保持；混合口径不是一次跨领域端到端运行。实际“子查询未实现”涉及 54 份，派生表或表函数拒绝涉及 98 份；类别和连锁错误可重叠。11 份原文件声明系统测试身份的补充回放均失败但异常为零，与主统计分开；详见[全量记录](mo-regression.md#2026-11-12-条件表达式二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** `CASE`、`IF`、`IFNULL`、`COALESCE`、`NULLIF` 的整数、文本、布尔和 NULL 子集已接入标量查询、过滤和写入谓词。100 份相关及守护原文件为 **40 通过、60 失败**，此前 38 份通过项保持；其他 909 份未在该阶段选择中重跑。完整类型转换、混合布尔/整数比较、有符号/无符号结果、持久视图及预处理类型推断仍有缺口；参考与取舍见 [ADR 0102](adr/0102-conditional-expressions.md)，具体结果见[阶段回归](mo-regression.md#2026-11-12-条件表达式阶段回归)。

**Confirmed（2026-11-12）：** LIKE/NOT LIKE 的有限文本、NULL、过滤、连接和写入谓词，以及 ASCII ILIKE、预处理参数和普通字符串中 `\_`/`\%` 的解析已有子集。96 份相关及守护原文件为 **38 通过、58 失败**，此前 37 份通过项保持；其他 913 份未在该阶段选择中重跑。持久视图中的 LIKE、非 ASCII ILIKE、显式 ESCAPE、完整类型转换及排序规则仍未对齐；见 [ADR 0101](adr/0101-like-and-string-escapes.md) 和[阶段回归](mo-regression.md#2026-11-12-like-阶段回归)。

**Confirmed（2026-11-12）：** BETWEEN 二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **37/960/7/4/1**（通过/失败/上游忽略/异常/未执行），两份另有清理写冲突。此前 37 份通过项保持；混合口径不是一次跨领域端到端运行。函数、表达式、子查询未实现分别涉及 338、160、54 份；派生表或表函数拒绝涉及 98 份，类别及连锁错误可重叠。[全量记录](mo-regression.md#2026-11-12-between-二进制全量与隔离复跑)记录了 LIKE 及解析器共同根因。

**Confirmed（2026-11-12）：** `BETWEEN` / `NOT BETWEEN` 已接入有界标量比较、过滤、连接及写入谓词；元组、完整隐式转换、错误和持久视图定义仍有缺口。121 份相关及守护原文件为 37 通过、84 失败，此前 37 份通过项保持；其他 888 份未在该阶段选择中重跑。完整限制与参考见 [ADR 0100](adr/0100-bounded-between.md)，官方逐文件证据见[阶段回归](mo-regression.md#2026-11-12-between-阶段回归)。

**Confirmed（2026-11-12）：** 普通表连接二进制的 72 领域、1009 份原文件均有报告；234 份含异常文件隔离复跑后的混合口径为 **37/960/7/4/1**（通过/失败/上游忽略/异常/未执行），三份另有同步超时或清理写冲突。领域口径及混合口径的语句异常仍分别为 29441 和 2029；混合结果不是一次跨领域端到端执行。此前 35 份通过项保持。实际错误中函数、表达式、子查询分别涉及 337、180、54 份；派生表或表函数拒绝涉及 98 份。类别重叠且可能连锁，不能直接推算修复收益；详见[全量记录](mo-regression.md#2026-11-12-普通表连接二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 普通表的有界连接子集已实现，阶段回归的 99 份原文件为 36 通过、63 失败，其他 910 份未在该阶段选择中重跑；先前 35 份通过项保持。110 条异常来自一份文件的显式测试身份与默认夹具不符；用该文件声明的身份补跑后进入比较但仍失败。连接视图/系统表、USING/NATURAL、混用逗号与 JOIN、派生表、spill 和完整资源治理等仍是缺口，参见 [ADR 0099](adr/0099-bounded-table-joins.md)与[阶段证据](mo-regression.md#2026-11-12-普通表连接阶段回归)。

**Confirmed（2026-11-12）：** 数值聚合二进制的 1009 份原文件已完成领域报告；234 份含异常文件全部隔离复跑。混合口径通过/失败/上游忽略/异常/未执行为 **35/962/7/4/1**，另有两份清理写冲突与文件状态重叠；不是一次跨领域端到端运行。此前 35 份通过项保持；本轮实际错误中 JOIN 拒绝涉及 155 份、多 FROM 拒绝 78 份、函数未实现 334 份；类别可重叠且可能连锁失败。完整口径和证据见[全量记录](mo-regression.md#2026-11-12-数值聚合二进制全量与隔离复跑)。

目标是固定版本 MO 的完整对外能力，而非现有应用 SQL 的子集。能力状态和已经实现的细节以
[兼容矩阵](compatibility.md)为准；阶段门禁见[路线图](roadmap.md)，原始回归记录见
[mo-regression](mo-regression.md)。本表是实施队列，不代表任何整类能力已验收。

基准为 `matrixorigin/matrixone@f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 和官方
`mo-tester@309a0ca650e0c55e90292767fd61e4976818d66d`；以下用例路径均相对其
`test/distributed/cases/`，同目录 `.result` 是原始预期。列出的文件是入口和代表样例，
不是限定范围；每项实施时须跑受影响的原始 case/result，记录失败、上游忽略和未执行，
不改预期或把自写测试当作替代。源码与本机 4.2.8 镜像是否同版仍为 Unverified。


## 当前最大的执行阻塞

**Confirmed（2026-11-12）：** 字符串函数最终二进制对 1009 份原文件完成 72 领域报告；领域口径 23/751/7/227/1，234 份异常文件隔离复跑后的混合口径 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句 40016/53078/1179/2029。2 份清理写冲突与文件状态重叠，混合结果不是一次跨领域端到端运行；35 份既有通过项保持。详见[全量记录](mo-regression.md#2026-11-12-字符串函数二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 关系别名二进制对全部 1009 份原文件完成领域报告，领域口径 23/751/7/227/1；234 份含异常文件隔离复跑后的混合口径为 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句 39960/53134/1179/2029。两份清理写冲突与文件状态重叠，混合结果不是一次跨领域端到端运行。全部原 case/result 摘要未变，具体口径和剩余异常见[全量记录](mo-regression.md#2026-11-12-关系别名二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 关系别名的全量混合报告中，函数未实现涉及 356 份、表达式未实现 173 份，JOIN 拒绝涉及 155 份，派生表/表函数拒绝涉及 98 份。长度及拼接函数名与未实现函数错误共现 219 条、涉及 64 份文件；各类可重叠且可能有连锁失败。字符串、整数、BOOL、DATE 和 NULL 的有界子集现已实现，完整转换、持久视图及字段标签仍未完成；参考和取舍见 [ADR 0097](adr/0097-string-functions.md)，[实际聚类](../compatibility/results/2026-11-12-alias-full-suite-clusters-macos-arm64.json)不等于通过收益。

**Confirmed（2026-11-12）：** 单来源关系别名和列限定已有有限实现；相关及守护原文件 96 份为 35 通过、61 失败，此前 35 份通过项保持，另 913 份未在新二进制上重跑。完整 JOIN、子查询和派生表仍未完成；详见[阶段回归](mo-regression.md#2026-11-12-单来源关系绑定阶段回归)。

**Confirmed（2026-11-12）：** 显式事务 DDL 二进制的 72 领域 1009 份文件均有报告；领域口径为 23/751/7/227/1，234 份异常文件隔离复跑后的混合口径为 35/962/7/4/1（通过/失败/上游忽略/异常/未执行），语句匹配/不一致/忽略/异常为 39924/53170/1179/2029。3 份同步连接超时或清理写冲突与文件状态重叠。混合口径不是跨领域端到端执行；详见[全量回归](mo-regression.md#2026-11-12-显式事务-ddl-二进制全量与隔离复跑)。

**Confirmed（2026-11-12）：** 显式事务 DDL 新二进制的 101 份相关及守护文件为 35 通过、66 失败，其余 908 份本阶段未重跑；32 份历史通过项保持。89 条异常均来自一个文件的测试会话身份不匹配，该文件使用其声明的测试身份补跑后仍有 39 条不一致。与旧二进制比较的一条删库匹配因单写者冲突造成后续状态差异而减少；详见[阶段回归](mo-regression.md#2026-11-12-显式事务-ddl-阶段回归)。

**Confirmed（2026-11-12）：** 删除索引后二进制的 72 领域 1009 份文件均有报告：领域口径 20 通过、754 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 32/965/7/4/1，语句 39510/53584/1179/2029。23 份含异常语句，2 份清理写冲突与文件状态重叠。混合口径不是一次跨领域端到端执行；详见[全量回归](mo-regression.md#2026-11-12-删除索引后二进制全量回归)。

该报告的实际未实现错误涉及函数 356 份、表达式 210 份、连接/别名/表函数 247 份、外键 66 份；显式事务 DDL 拒绝有 179 条/37 份。各类别可能重叠或包含连锁错误，不能直接推定修复收益。显式事务中的有限库、表、视图及索引 DDL 已按 [ADR 0095](adr/0095-explicit-transaction-ddl.md) 接入已有 redb 事务；完整并发、授权 DDL 与失败语义仍须继续验证。逐项分类见[机器证据](../compatibility/results/2026-11-12-drop-index-full-suite-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** 对已有行创建索引后二进制的 72 领域 1009 份文件均有报告：领域口径 20 通过、754 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 32/965/7/4/1，语句 39470/53624/1179/2029。此前 31 份通过项保持；23 份含异常语句、2 份清理写冲突与文件状态重叠。混合报告不是一次跨领域端到端运行；详见[全量回归](mo-regression.md#2026-11-12-对已有行创建索引后二进制全量回归)。

删除索引阶段先重跑 81 份相关及守护文件，32 通过、49 失败；32 份历史通过项保持。该阶段报告的 928 份未重跑项随后在本节首段的删除索引二进制全量运行中得到记录；详见[阶段回归](mo-regression.md#2026-11-12-删除索引阶段回归)。

此前对已有行建索引的阶段回归另有 101 份相关及守护文件：32 通过、69 失败；89 条异常另用原文件 dump 夹具补跑后进入比较。两条先前匹配因新建成功而 DROP INDEX 当时尚未实现变为不一致；详见[阶段回归](mo-regression.md#2026-11-12-对已有行创建索引阶段回归)。

全量混合报告的未实现错误聚类涉及函数 356 份、表达式 210 份、连接/别名/表函数 247 份，外键 66 份；`SHOW` 的 `ShowVariable` AST 涉及 111 份，包含不同 SHOW 语句而非单一系统变量根因。同一文件可重叠，且可能有前置或连锁错误；进一步分类见[机器证据](../compatibility/results/2026-11-12-create-index-full-suite-clusters-macos-arm64.json)。函数名是 SQL 共现而非已证实的失败函数；实施时须核实实际语义与依赖。建表时有限普通/唯一索引、有限 SHOW INDEX 和对已有行创建索引已落地；优化器、ALTER INDEX、单项 INDEX 权限和完整约束仍缺失，见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0092](adr/0092-show-index.md)、[ADR 0093](adr/0093-create-index.md) 和 [ADR 0094](adr/0094-drop-index.md)。

**Confirmed（2026-11-12）：** JSON 二进制的 72 领域全部 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件独立复跑后混合口径为 31/966/7/4/1，语句 37601/55493/1179/2029。此前 31 份通过项保持；23 份含异常语句、2 份有清理写事务冲突。另以不同的 root/dump 夹具补充回放 11 份，均仍失败，原先完全异常的 `clone_dup.sql` 已进入比较。混合结果不是一次跨领域端到端运行；异常不能等同独立 SQL 缺陷，详见[全量回归](mo-regression.md#2026-11-12-json-二进制全量与隔离复跑)。

JSON 列已有[有限子集](adr/0090-json-columns.md)，比较、排序、函数和完整转换仍缺失。新报告中表约束、ALTER、列选项实际错误分别涉及 158、74、82 份；约束首个被拒项按 AST 分类为普通索引 80、唯一约束 48、外键 64、全文索引 9 份，另有 37 份实际遇到 `CREATE INDEX` 未实现。同一文件可属于多个类别，不能按数量推定通过数。索引须完整维护事务、数据和元数据，不能静默忽略声明；具体根因及逐项证据见[分类报告](../compatibility/results/2026-11-12-json-full-suite-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** BIGINT UNSIGNED 阶段 72 领域的 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后的混合口径为 31/966/7/4/1，语句 37145/55949/1179/2029。23 份含异常语句，2 份有清理写事务冲突；一次隔离复跑超时，延长时限后取得失败报告。显式 root 夹具的补充回放另行记录，混合结果不是一次跨领域端到端运行。详见[全量回归](mo-regression.md#2026-11-12-bigint-unsigned-子集与全量回归)。

BIGINT UNSIGNED 的 u64 值、单列主键、有限比较和自增、持久化及客户端已有[子集](adr/0089-unsigned-bigint.md)，`LAST_INSERT_ID()` 的 uint64 读回见 [ADR 0141](adr/0141-auto-increment-create-start.md)；完整转换和运算仍有缺口。本次实际建表/加列错误中表约束涉及 158 份、ALTER 操作 74 份、列选项 82 份、JSON 55 份；类别与文件可重叠，约束和 ALTER 各含多种语义，不能把数量当作预计修复数。

**Confirmed（2026-11-12）：** BOOL 阶段 72 领域的 1009 份文件均有报告，领域口径为 19 通过、755 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后混合口径为 31/966/7/4/1，语句 36649/56445/1179/2029。混合口径中 23 份含异常语句，2 份有清理写事务冲突，显式 root 会话的 12 条语句仍未执行；混合结果不是一次跨领域端到端执行。BOOL 仅有[有限子集](adr/0088-boolean-columns.md)，非 0/1 整数赋值仍拒绝，详见[全量回归](mo-regression.md#2026-11-12-bool-列子集及全量回归)。

BOOL 阶段的实际建表/加列错误涉及表约束 158 份、ALTER 操作 74 份、BIGINT UNSIGNED 73 份、JSON 53 份；这是旧二进制统计。同一文件与多类错误可重叠，也可能有后续阻塞。此前表约束的逐语句分类见[机器证据](../compatibility/results/2026-11-12-defaults-table-constraint-clusters-macos-arm64.json)。

**Confirmed（2026-11-12）：** TIMESTAMP 阶段 72 领域的 1009 份文件有报告，领域口径为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行；234 份含异常文件隔离复跑后混合口径为 30/967/7/4/1，语句 36434/56660/1179/2029。混合结果包含 2 份准备/清理错误和 23 份含异常语句的文件；显式 root 夹具连接失败的 12 条语句仍未执行。混合口径不是一次跨领域端到端执行。TIMESTAMP 和会话时区仅有[有限子集](adr/0087-timestamp-session-time-zone.md)，夏令时边界仍与参考服务不同，详情见[全量回归](mo-regression.md#2026-11-12-timestamp-与会话时区阶段回归)。

**Confirmed（2026-11-12）：** DATETIME 阶段冻结二进制对 1009 份原 case 的 72 领域官方执行均有报告；领域口径为 18 通过、756 失败、7 上游忽略、227 异常、1 未执行。234 份含异常文件独立复跑后混合口径为 30/967/7/4/1，语句 35014/58080/1179/2029；2 份有准备/清理错误，与文件状态重叠。混合结果不是一次跨领域端到端执行，详见[全量回归](mo-regression.md#2026-11-12-datetime-二进制全量及隔离复跑)。

DATETIME 列、精度、单列主键和有限比较已有[子集](adr/0085-datetime-columns.md)。新混合报告的实际错误中，表约束和 ALTER 操作分别涉及 154、74 份，但各自混有多种语义；TIMESTAMP 类型涉及 103 份。列选项错误经 MySQL AST 解析后，首个被拒选项为字面量默认值的涉及 87 份，其他有 UNIQUE、COMMENT、表达式默认值等，见[分类证据](../compatibility/results/2026-11-12-datetime-ddl-option-clusters-macos-arm64.json)。这些文件可重叠，也可能继续被其他缺口阻断，不能当成修复后通过数。DATE 阶段另有影响数据的整数谓词/DELETE 对照差异，见 [ADR 0084](adr/0084-date-columns.md)。

字面量默认值已有[有限子集](adr/0086-literal-column-defaults.md)，动态表达式、完整类型转换和 ALTER 仍是缺口；上述 87 份的统计来自此前 DATETIME 二进制，不代表当前已解除的文件数。新二进制的[全量及隔离报告](mo-regression.md#2026-11-12-字面量默认值阶段回归)中，TIMESTAMP 缺失涉及 107 份；表约束错误经 AST 分类为外键 64、唯一约束 47、普通索引 80、全文索引 9 份，类别可重叠，且存在其他后续阻塞。
已按建表依赖聚类补 TINYINT/SMALLINT 的四种有符号和无符号窄整数，取值范围、持久格式和客户端边界见 [ADR 0079](adr/0079-narrow-integer-types.md)；随后补 INT UNSIGNED、MEDIUMINT 和整数声明宽度及所测元数据，详见 [ADR 0080](adr/0080-integer-32-types.md)。旧二进制混合报告中 403 条建表失败直接报告 CHAR 未实现，涉及 154 份文件；现已补 [CHAR 列子集](adr/0081-char-columns.md)，不能把 154 份当成已修复文件。同一报告中 193 份文件的 618 条错误直接报告 DECIMAL 建表或加列未实现，现已补[精确 DECIMAL 列子集](adr/0082-decimal-columns.md)，这些文件仍可能被完整 DECIMAL 算术、日期、字符语义及约束阻断。函数、语法/表达式和连接/事务是不同根因簇；不能将缺表连锁错误当作独立修复收益。COUNT/MIN/MAX/SUM/AVG、GROUP BY/HAVING 均只有子集；完整聚合、类型/连接依赖、spill 与字段标签仍有缺口，见 [ADR 0078](adr/0078-bounded-grouped-aggregation.md)和 [ADR 0098](adr/0098-numeric-aggregates.md)。

**Confirmed：** 早期 72 领域回归选中 1009 个文件，汇总为 5544 success、24706 failed、
1179 ignored、64873 abnormal，649 个文件没有比较结果；这些数字来自旧二进制，不能当作当前覆盖率，
也不能把 abnormal 或无结果文件逐条算成 SQL 缺陷。`database/config_1.sql:2` 建账号之后即切换身份，
当时建账号失败；官方测试器 `ConnectionManager.getConnection` 在新连接失败后将 `isServerUp`
设为 false，后续连接直接返回空。因此这类后续结果首先标记为**连接/租户阻塞，原因待解除后复测**，
还需逐个区分其余 abnormal 原因，不能宣称上述全部数字都是账号导致。

**Confirmed：** 目前已支持有限的账号创建/删除、初始管理员登录及参数化账号创建，见 [ADR 0020](adr/0020-account-login-slice.md) 至 [ADR 0023](adr/0023-account-prepared-creation.md)。系统及非系统账号的有限普通用户、默认角色登录、建库授权/撤销、库表所有权和单个用户/角色删除见 [ADR 0025](adr/0025-default-role-login.md) 至 [ADR 0027](adr/0027-system-roles-lifecycle.md)。`public` 与直接角色成员、批量用户创建/删除见 [ADR 0029](adr/0029-public-and-role-membership.md) 和 [ADR 0030](adr/0030-batch-user-ddl.md)。租户初始管理员及普通用户的有限改密见 [ADR 0031](adr/0031-alter-user-password.md)；`role6` 改密后的连接阻塞解除，但两个原始改密文件仍失败，系统启动用户持久改密及相同 root 夹具下的连接阻塞修复见 [ADR 0038](adr/0038-system-bootstrap-credentials.md) 与[原始回归](mo-regression.md#系统启动用户改密阶段复测)；显式 public 登录和完整用户选项仍缺失。多个角色对多个用户的直接成员授撤子集见 [ADR 0032](adr/0032-batch-role-membership.md)；多级角色继承和部分权限传播见 [ADR 0033](adr/0033-role-inheritance.md)；普通用户有限主副角色切换见 [ADR 0034](adr/0034-set-role.md) 和 [ADR 0036](adr/0036-secondary-roles.md)；完整用户选项、管理员及事务角色切换、完整副角色和继承、完整对象权限、通用权限和连接关闭仍缺失；连接异常不逐项算独立 SQL 缺陷。
库级建表权限授撤、角色继承和删库清理有有限实现，见 [ADR 0035](adr/0035-database-create-table-grants.md)；表数据权限授撤和对象生命周期有有限实现，见 [ADR 0039](adr/0039-table-data-grants.md)；已支持权限的条件撤权见 [ADR 0040](adr/0040-revoke-if-exists.md)。其他通用权限及完整副角色仍为缺口。账号生命周期、授权、断连/撤销和持久性仍须贯穿真实连接交付，未支持的服务端操作要求明确拒绝，客户端自动回退仍需单独验证。

CREATE/DROP/ALTER USER 和 CREATE/DROP/ALTER ROLE 的账号级授权已有普通角色子集，并在实际操作的写事务内检查权限；角色修改目前只有改名，限制和格式见 [ADR 0041](adr/0041-account-management-grants.md)、[ADR 0046](adr/0046-alter-role.md)。库级 CREATE TABLE 和普通角色转授有有限实现，见 [ADR 0042](adr/0042-create-table-grant-option.md) 和 [ADR 0043](adr/0043-role-grant-option.md)；账号级 DROP DATABASE 与库级 DROP TABLE 的授撤和转授见 [ADR 0044](adr/0044-drop-privileges.md)。权限缓存开关和单表 SELECT 缓存见 [ADR 0045](adr/0045-privilege-cache.md)；`MANAGE GRANTS` 角色成员管理及其转授选项见 [ADR 0047](adr/0047-manage-grants.md)，账号、数据库和表级 `ALL` 的有限转授见 [ADR 0048](adr/0048-account-all.md)、[ADR 0049](adr/0049-database-all.md)、[ADR 0050](adr/0050-table-all.md)。单项表权限和视图 SELECT 已有有限转授选项，见 [ADR 0074](adr/0074-individual-table-grant-option.md)、[ADR 0075](adr/0075-view-select-grant-option.md)；其他权限及内置角色转授、完整 public 自定义授权和完整缓存仍为缺口。

2026-11-11 已补视图 DDL 权限、定义者/调用者视图及有限 SELECT/OWNERSHIP 授撤和转授，见 [ADR 0062](adr/0062-view-privileges.md)、[ADR 0064](adr/0064-definer-view-slice.md)、[ADR 0065](adr/0065-invoker-views.md) 和 [ADR 0076](adr/0076-view-ownership.md)；多表视图、完整权限、视图元数据与依赖重绑定仍缺失。密码强度、认证重试及租户级历史已有有限实现，见 [ADR 0066](adr/0066-password-validation.md)、[ADR 0067](adr/0067-login-retry.md)、[ADR 0069](adr/0069-password-history.md)；完整密码生命周期仍缺失。`mo_user`、`mo_role`、`mo_account`、`mo_database`、`mo_tables`、`mo_indexes` 只有真实状态的有限只读投影；数据库、表和索引已有持久数字 ID，`mo_columns` 仅提供 JOIN/statistics 所需 8 字段并支持三表 JOIN，有界 statistics 复用同一投影。索引 COMMENT 与 USING BTREE 已从同一 `Schema.indexes` 投影到目录和 SHOW，FULLTEXT、其他算法及完整索引选项仍缺失。隐藏行身份、`mo_role_privs`、完整系统表/列及完整 information_schema 仍未实现，旧物理 `mo_catalog` 未迁移或覆盖。会话角色的阶段结果与 `current_role()` 预处理回退差异见[当时回归](mo-regression.md#会话当前角色阶段复测)；全量证据以本页上方链接的独立运行口径为准。

## 领域与依赖

“前置”表示阻断其他领域的真实验证或替换；“可并行”表示可独立开发，不表示可跳过其自身的事务、
安全、恢复门禁。路径前缀 `R1`–`R8` 对应下方真实来源及取舍，均为候选或已有基础，
不是未经实验就决定引入的依赖。

| 能力 / 次序 | 对外影响与现状 | 代表性 MO 原始用例 | 阻塞与借鉴 |
|---|---|---|---|
| 租户、账号、登录 | 已支持账号创建/删除、初始管理员及系统与非系统账号普通用户默认角色登录子集；`ALTER ACCOUNT`、状态、主动断连和完整身份缺失，其他用户连接仍阻断后续用例 | `database/config_1.sql`、`system_variable/lower_case_table_names.sql`、`tenant/privilege/create_account_case_sensitive.sql`、`statement_query_type/prepare.sql` | **前置**：补齐账号生命周期、用户/角色和撤销语义；参考 R1/R2/R3，当前取舍见 ADR 0020/0021/0022/0025/0027。 |
| 用户、角色、权限 | 普通用户支持默认/public 角色登录、有限直接角色成员、建库授权、库级建表授权、表数据授权和所有权，批量用户创建/删除和角色 DDL 子集；完整用户选项、完整角色继承与切换、public 对象授权、其他通用权限、完整对象权限和管理语义缺失 | `tenant/privilege/role.test`、`tenant/privilege/owner.sql`、`tenant/privilege/alter_user_password.sql` | **前置**：按资源、会话与缓存统一验证授权，覆盖跨账号和撤销；R1/R2，有限实现取舍见 ADR 0025/0027/0028/0029/0030/0035/0039。 |
| 协议与客户端 | MySQL 握手、二进制预处理、结果元数据和初始化只有子集；SQL `PREPARE`/用户变量已有会话子集，完整语句、能力协商/TLS 未完成 | `prepare/prepare.test`、`prepare/prepare_transaction.sql`、`dml/show/show.test` | 登录与结果正确性是**前置**；其他客户端能力可并行。认证评估 R2；SQL 子集复用现有解析与参数绑定，取舍见 [ADR 0018](adr/0018-session-sql-prepare.md)。 |
| 类型、转换和 DDL | 字符/数值/时间/JSON/向量等只有部分类型，ALTER、默认值、排序规则等会影响建表和读取 | `dtype/char.test`、`dtype/decimal_256.test`、`ddl/alter_table_change_column.sql` | 类型和目录是查询/迁移**前置**，可分类型并行；R4 的列式类型可复用，但转换/错误须按 MO 验证。 |
| DML、约束、索引 | 基础行写入及有限二级索引的创建、删除存在，复合主键、外键、ALTER INDEX、多表 DML 等缺口影响数据完整性和执行 | `dml/insert/on_duplicate_key_edge.sql`、`dml/update/update_index.test`、`ddl/desc_table_with_foreign_key.sql` | 完整约束、索引事务和恢复是**前置**；有限索引的事务和恢复证据见 [ADR 0091](adr/0091-secondary-indexes.md)、[ADR 0093](adr/0093-create-index.md)、[ADR 0094](adr/0094-drop-index.md)，存储以 R5 为基础，不照搬 MO 物理格式。 |
| 事务与隔离 | 当前单写者及事务子集无法保证 MO 所有并发、savepoint、DDL 和隔离语义 | `optimistic/isolation_1.sql`、`optimistic/isolation_2.sql`、`prepare/prepare_transaction.sql` | **前置**：事务历史、错误原子性、冲突、崩溃恢复；R5 只提供存储事务，不替代 MO 语义验证。 |
| 跨库/跨授权租户统一事务 | 当前会话绑定不可变单租户，只有单写许可；没有共享一致快照并整体提交/回滚的统一事务 | 现有隔离、权限及跨租户负向用例，另需多库/多租户原子性和故障注入 | 后续增强：同一 MO 体系内统一快照和提交事实，跨租户显式授权，授权执行上下文与数据租户身份分离；多连接独立提交或补偿不算完成。单机稳定后专项实施，跨实例 Data Branch 不扩成跨独立实例分布式事务。 |
| IN、连接、聚合、子查询、窗口、优化 | 标量及行值 IN 列表有有限子集；独立单列和行值 IN/NOT IN 子查询已有有界 MARK 执行与复合键探测，相关外层引用支持按行 EXISTS、标量和 IN/NOT IN 子范围；通用 UNION、双重括号标量 IN、完整转换、多表与分析查询和计划选择仍缺失 | `operator/row_constructor.sql`、`optimizer/in_domain.test`、`join/join.sql`、`subquery/subquery-with-in.sql`、`window/window.sql`、`optimizer/joinorder.test` | 可与账号开发**并行**，正式组合查询依赖类型/快照/授权；IN 取舍见 [ADR 0024](adr/0024-in-list.md)，独立/相关子查询执行见 [ADR 0106](adr/0106-independent-predicate-subqueries.md)，连接/聚合仍须实验 R4 的 planner、内存和取消，避免重写成熟算子。 |
| 向量、ANN、全文融合 | 当前是部分 f32/f64 精确距离；FULLTEXT 已有 default/ngram、自然语言/布尔 MATCH、TF-IDF/BM25 与当前事务行集子集，无持久 posting、ANN 或完整融合检索 | `vector/vector_ivf.sql`、`vector/vector_index.sql`、`fulltext/fulltext.sql`、`fulltext/fulltext_bm25.sql` | [第 51 块官方回放](mo-regression.md#2026-11-16-fulltext-defaultngram-分词match-评分与事务行集)仅 index metadata 严格完整通过；JSON/gojieba、JOIN/派生/视图、关联、恢复和大表资源仍未验收。验证过滤召回、更新/删除/回滚和重建，不能只测搜索速度。 |
| JSON 与扩展函数 | JSON 类型/路径/函数、文本/时间及其他扩展函数缺失 | `dtype/json.test`、`function/func_json_length2.test`、`function/func_upper_lower.sql` | 可**并行**；R4/已有 Rust 库只处理通用部分，路径、类型、NULL 和错误须经原始结果验证。 |
| 导入、导出、备份恢复 | CSV/JSONL/Parquet 导入、快照和一致恢复缺失；不能安全搬运或恢复数据 | `load_data/load_data.sql`、`load_data/load_data_parquet.sql`、`snapshot/snapshot_restore_table_level.sql` | **替换前置**；R4 的格式 reader/writer、R8 的一致快照思路可评估，恢复须覆盖目录、索引、权限和版本。 |
| 迁移、校验与回退 | 现有 redb 和自增 sidecar 无 MO 数据迁移或新库写后回传；直接换镜像会丢失原有数据语义 | `load_data/load_data.sql`、`snapshot/snapshot_database_level.sql`；迁移/回退没有单个原始 case 可完全覆盖 | **替换前置**；原 case 验证相关能力，另在隔离数据上演练一致导出、schema/数据/索引/权限校验与写后回退；参考 R8，不假设 MO 支持 MySQL 专属锁语义。 |
| 同负载资源验收 | 只有组件/空服务测量，没有与 MO 同数据、功能和持久性下的 CPU/RSS、吞吐和尾延迟对比 | 使用已通过的上述原始 case 作为正确性门槛；无单一原始 case 能证明资源目标 | **替换前置**；测冷启动、空闲、读写/向量混合及恢复，固定版本、并发、预算和原始数据；不以关闭功能或降低召回换取资源数字。 |
| 快照/PITR、发布订阅、CDC、过程/UDF、集群 | 历史、共享、扩展及分布式能力尚未完整实现或验证；单机子集不代表全功能替代 | `snapshot/snapshot.sql`、`tenant/pub_sub.sql` | 与单机基础可**并行**设计；正式能力依赖事务、权限和恢复；单机不强制启动 MO 的 CN/TN/LogService 拓扑。 |
| 租户级、实例级及跨实例 Data Branch | 当前没有 Data Branch、snapshot 或 PITR 实现；redb COW 不是低成本整体分支，`mors.redb` 与 `sequences.redb` 尚未纳入共同分支点 | `git4data/branch/privilege/branch_privilege.sql`、固定 MO 的 snapshot/clone 层级及 branch protect snapshot 设计，另需整体闭包和恢复验收 | 单机稳定后的重点：统一时间点、源版本保留/GC、元数据/数据/序号/依赖闭包、凭据与外部任务安全、格式兼容、加密传输及恢复验证；源写隔离且源回收不损分支。逐表复制不冒充整体分支，合并另行验收，不对生产数据操作；当前只保留 ADR 0122 边界，不预选技术栈。 |

## 来源、复用与取舍

- **R1 MO：** [`pkg/frontend/authenticate.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/authenticate.go) 的 `GetTenantInfo`、`TenantInfo` 和权限检查，以及 [`pkg/frontend/session.go`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/session.go) 的身份绑定，是登录输入和权限行为的参考；不复制与原 CN/TN 耦合的前端、系统表和服务拓扑。
- **R2 MySQL 服务认证：** 上游 [go-mysql v1.16.0 `server/authentication_handler.go`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/authentication_handler.go) 的成功钩子已用于修复认证前切库，见 [ADR 0015](adr/0015-authenticated-initial-database.md)；其 `Conn.salt` 不公开、默认 `Credential` 只接受原始密码。现复用原服务端的受维护局部分支，支持摘要和随机挑战，取舍、实验及同步成本见 [ADR 0019](adr/0019-native-hash-protocol.md)；初始管理员目录接入见 [ADR 0020](adr/0020-account-login-slice.md)。候选 [Vitess v0.22.4 `go/mysql/auth_server.go`](https://github.com/vitessio/vitess/blob/v0.22.4/go/mysql/auth_server.go) 的静态摘要认证短响应会 panic、超长有效响应可被接受；[真实握手实验](../experiments/README.md#7-使用密码摘要进行-mysql-认证的最小实验)验证接口边界校验长度可避开此问题，直接更换网关仍须验证预处理、资源和生命周期。
- **R2 接口约束：** 上游 go-mysql 的[初始连接](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/conn.go)和[认证切换](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/server/resp.go)用 `math/rand` 的 [`RandomBuf`](https://github.com/go-mysql-org/go-mysql/blob/v1.16.0/mysql/util.go) 生成挑战；当前局部分支已改为 `crypto/rand`，这不能单独证明认证安全。另外，[go-sql-driver/mysql v1.10.1](https://github.com/go-sql-driver/mysql/blob/v1.10.1/auth.go) 拒绝第二次认证插件切换；不能通过无条件再发一次切换包绕过私有 salt，当前路径已验证一次切换。
- **R3 租户键：** [CockroachDB `pkg/keys/sql.go`](https://github.com/cockroachdb/cockroach/blob/master/pkg/keys/sql.go) 的 SQL codec/租户前缀值得借鉴：身份必须进入所有对象访问的存储边界；具体是否使用键前缀、独立存储或其他方式须实验并覆盖已有格式升级。无需引入其分布式集群来支持本地模式。
- **R4 查询：** [Apache DataFusion `datafusion/core/src/physical_planner.rs`](https://github.com/apache/datafusion/blob/main/datafusion/core/src/physical_planner.rs) 与 [`physical-plan/src/windows/window_agg_exec.rs`](https://github.com/apache/datafusion/blob/main/datafusion/physical-plan/src/windows/window_agg_exec.rs) 提供成熟执行计划/窗口算子；优先评估嵌入而非重写。其默认 SQL 方言、资源、授权、事务和取消不自动等同 MO，必须先实验并补齐适配。
- **R5 存储：** [redb](https://github.com/cberner/redb) 是当前已接入的事务组件；[已有 COW/WAL 与进程强杀实验](../experiments/README.md#3-本地事务是否要先自研-wal)支持先复用，不证明完整故障模型、并发语义或在线备份。SQLite 是实验比较，不是拟将 Rust SQL 内核整体替换为 SQLite。
- **R6 向量：** [USearch `rust/lib.rs`](https://github.com/unum-cloud/usearch/blob/main/rust/lib.rs) 的过滤搜索已有[可运行实验](../experiments/README.md#4-向量索引标量过滤与事务可见性)；MO `pkg/vectorindex/hnsw/model.go` 亦使用 USearch。参考 [pgvector `src/ivfbuild.c`](https://github.com/pgvector/pgvector/blob/master/src/ivfbuild.c) 比较 IVF 构建与召回；已有实验不等于生产可见性、恢复或 IVF 已完成。
- **R7 全文：** [Tantivy `src/indexer/index_writer.rs`](https://github.com/quickwit-oss/tantivy/blob/main/src/indexer/index_writer.rs) 是可评估的索引组件，不假定其分词/评分、事务可见性及 MO 行为相同；须对照 MO 原始全文 case 及更新/恢复场景后选型。
- **R8 导出与备份：** [MyDumper 一致快照设计](https://github.com/mydumper/mydumper#how-does-consistent-snapshot-work) 展示并行导出需要共同一致点；不假设其 MySQL 锁协议可原样用于 MO 或本内核。实际工具选型还要验证许可证、类型、权限、错误和双向回退。

外部链接指向查询时的上游源码位置；正式引入依赖前应固定版本、记录许可证和本地实验结果。

## 2026-12-12 首表事务 DDL

Rust 会话在 write::execute 访问已存在目录前按 schema 拒绝 CREATE。VARCHAR、复合主键和普通索引共享此准入根因。修后仍沿既有 SQL/Rocks 写事务发布目录、索引项及行。重复键 SQLSTATE、缺表错误码、隔离变量显示和谓词 EXPLAIN 独立登记，不归到建表根因。新的首差先还原其表定义再归因。[八域盘点、原始双连接输出与缺测条件](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

第二个业务首差为第四张表 resource_tag 的普通复合唯一索引。在参考端与第一批候选分别执行原 DDL 和唯一索引、默认自增、无显式主键的独立形状，可定位到显式事务 CREATE 的同一 schema 准入。第二批复验覆盖语句失败后的剩余行和回滚。官方 pessimistic_transaction/create_table.sql:5 转为匹配，第 6 行 ALTER 私有表报 1235，落在列存生命周期操作的另一处分派边界。变量读取及四个无直接原例的函数已有独立差分。[入口和回放](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

真实 MOI 的第 83 项 workflow_agent_search_index 是默认全文索引在事务内建表的准入差异。第 138 项及第 152 项分别依赖 CHAR 复合键、同事务中新父表的外键绑定。它们可用 226 项原始定义独立重放。固定 MO 的正规配置初始化器已从空库完成，生成 226 表。乐观事务模式的连接间 DDL 并发及显式 DROP 的可见性均为独立 Gap。[逐表复验](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

第四批在 local-dev 完成正规初始化，现役服务启动时调用 existing-install → HandleCreateFrameworkDeps。在同版参考和第四候选的合成库中，该函数尝试添加的九个列已全部存在。固定 MO 的错误均为 1060/HY000，第四候选均为 1235/0A000。MOI 只在识别重复项后复核 information_schema。该差异与官方 ALTER 原件同属事务生命周期分派，真实增列、复合 ALTER 的原子性及回滚仍须单独验收。[固定 MO](../compatibility/results/2026-12-12-moi-bootstrap/ref-framework.tsv) · [第四候选](../compatibility/results/2026-12-12-moi-bootstrap/fourth-framework.tsv)

### MOI 租户与授权依赖

- 租户第 46 张表首次使用事务内联 ngram 索引，已归入私有新表的索引准入。第六候选可初始化 200 张租户表。多词排名、posting 物化、其他分词器和并发恢复另列。[固定 SQL 与业务读回](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)
- 产品权限探测独立于租户建表。固定 MO 可切换 moadmin，第六版角色入口对引导管理员返回 1235。后续需区分系统身份和普通已授权身份，验证授权、拒绝、角色切换及实际行列过滤。[两端对照](../compatibility/results/2026-12-12-moi-bootstrap/ref-iam.txt)
- 现役 profile 的已有 UC 测试账号已完成真实 OIDC 会话及工作区列表读回。隔离候选也已完成正规回调。新合成用户创建工作区后能够从列表读回同一 ID，获取工作区权限判定时返回 503。[认证预检](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-uc-existing.log)

- 工作区权限查询的 503 归入身份与查询两域。产品从 CurrentPrincipalRoles 读取角色绑定和成员事实，再投影角色能力。该 HTTP 码对应多种原因，需用原 DAO、同角色正反例和 4.2.8 独立空库区分。工作流终态、知识库内容和重连后业务读回尚待验。[隔离产品入口](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-sixth-workspace.log)
- 运维域记录一项进程强杀后的差异。4.2.8 对照完成 226 张系统表及 200 张租户表初始化，立即重启 MOI 时进程租约检查报失，候选同场景 HTTP 200。需核对新会话自身的租约时钟、注册时序和旧实例有效期，再判定符合的行为。[4.2.8](../compatibility/results/2026-12-12-moi-bootstrap/local-dev-428-tenant.log)

- 同样的空库及产品入口下，4.2.8 的角色判定返回 46 项，知识库元数据可创建读回，工作流可发布并请求执行。第六候选在这三个入口都出现 1235/0A000 的未实现表达式诊断。独立角色绑定探针七项双边一致。下一步沿实际失败的查询检查 SQL 绑定与求值。[业务对照和时间窗口](../compatibility/results/2026-12-12-moi-bootstrap/entry-inventory.md)

### 通用正则谓词与产品依赖

第六候选三个业务请求的角色读取经过同一条带正则条件的 JOIN。第七候选已支持固定 MO 的正向和否定谓词，接下来分别核实非法模式诊断、字段元数据和第七候选上的真实授权。租户删除被其他库事务阻塞另归并发准入。第六候选的 Linux 门禁还发现列存对象损坏检测在偏移 184 未报错，需要排查缓存识别同一对象版本的条件。[MOI 问题和依赖](../compatibility/results/2026-12-12-moi-bootstrap/moi-business-status.md) · [SQL 差分](../compatibility/results/2026-12-12-moi-bootstrap/seventh-regexp-delta.tsv)

### 按字符串主键定位写入

会话表更新已映射为表、索引、读写、事务域的通用访问路径。第九候选在列存单列 VARCHAR 主键和字符串等值常量条件下使用现有主键读。已核对剩余条件、并发可见、提交、回滚与重开。复合键、转换比较、其他列类型及大并发吞吐分别待验。[版本、样本及 SQL](../compatibility/results/2026-12-12-moi-bootstrap/point-dml-comparison.md)

第九候选在真实 MOI 上读回新工作区 46 项权限、创建及读取知识库元数据。语义模型创建和工作流发布仍独立开放。通用写入性能的下一处依赖是外键反向目录查找。同一张会话表只有一行时，将同库无外键表总数从 1 增至 226，UPDATE 中位数从 0.464 增至 10.802 ms。采样命中锁分类和写入阶段的 `foreign_keys::dependents`。修复应以事务内创建、回滚、并发父子写入、拒绝与级联为门禁。[目录实验](../compatibility/results/2026-12-12-moi-bootstrap/point-dml-comparison.md) · [业务差异](../compatibility/results/2026-12-12-moi-bootstrap/moi-business-status.md)
