# MO 全能力对齐：第一批冻结候选实测

## 范围与身份

- 基线提交 `578cc73ba5ad256fc29afe32b12bf6fe4cd28594`；基线 `mors` SHA-256 `44a57c71ee140d6d5cbe55ab7d1ba30af39545b7de8b6f38ad69c06e487369c0`。
- 组合候选 `mors-alignment-publication-cancel` SHA-256 `7aed8d448a0e842227088af12c4b919c17d8f59006680f338274df18180e4fc0`，包含多表 DELETE、极值未定型 NULL 和列存发布准备取消。
- 固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，本地 `mo-service` SHA-256 `a7db832a267d8c2965887913591965344bf3adb6ac06a2112c5c0b79b7dce0e9`；`libmo.dylib` 为 `7d21d8ebfcda2a628139e9381d9fac9a2f8f8b33b153ad6f4c4d996dbcb3aed9`，`libusearch_c.dylib` 为 `7f6c1d757dccbbcbb98053fb86599df3cf8c666608370c8a232baa47f4a27915`。
- tester `309a0ca650e0c55e90292767fd61e4976818d66d`；候选回放的 tester diff SHA-256 `7de6d54e64cfcde1f8181bf1d054facbf5e8c3dfe1efdc9fe2d0a218edf87812`、类和 JAR 合集 SHA-256 `59dd596e085da34b264c4bcc6d10e1a5eafc3765d71624bdb72497c428108fc3`。原始 SQL、结果、资源与严格元数据比较保持原样；两次套件的 `inventory.json` 逐字节相同，包含逐文件输入摘要。
- macOS ARM64，回环临时库和合成管理员连接，`REPEATABLE-READ`。套件并行 2，领域预算 90 秒；定向单文件预算 180 秒。Java 客户端读取预算 6 秒。

## 官方原文件

本机完整报告在 `target/mo-regression/alignment-9UgX0W3f-publication-suite/`。回放退出 1，72 个领域和 1,009 个文件均有编排条目。45,016 条实际比较中 **31,270 匹配、13,746 差异**，另有 853 上游忽略及 29,925 异常计数。文件状态：94 通过、378 失败、6 上游忽略、230 异常、301 缺执行覆盖记录。`dml`、`function`、`optimizer` 超过领域预算，分别见子报告 `-012`、`-019`、`-031`。此次与完整构建测试有重叠，基线没有 `function` 领域超时；总匹配数不能直接归因于产品行为。各定向结果独立保留，未回填到套件原始计数。

| 原文件／领域 | 相对标签 | 匹配／差异／忽略／异常 | 结论 |
| --- | --- | --- | --- |
| `metadata` | `publication-suite-027` | 34 / 0 / 0 / 0 | 两份原文件全部通过 |
| `dml/delete/delete_multiple_table.sql` | `publication-target-multiple` | 89 / 0 / 2 / 0 | 已执行的严格比较通过 |
| `dml/delete/delete.test` | `publication-target-delete` | 289 / 29 / 22 / 8 | 首差第 99 行有序 DELETE；还存在大批量写入超时和后续断言差异 |
| `function/func_aggr_min.test` | `publication-target-min` | 54 / 10 / 7 / 0 | 极值未定型 NULL 之外仍有差异 |
| `function/func_aggr_max.test` | `publication-target-max` | 214 / 12 / 2 / 0 | 极值未定型 NULL 之外仍有差异 |
| `dml/update/update.test` | `publication-target-update` | 159 / 9 / 17 / 0 | 第 33–34 行通过；独立差异保留 |

标签统一加 `alignment-9UgX0W3f-` 前缀。套件 JSON 的 SHA-256：

| 文件 | SHA-256 |
| --- | --- |
| `inventory.json` | `1f8a0da8dcec5e0b0d7865d5257bcba8e9177e0e0fca7cb104c58c7f81a4a4ed` |
| `domains.json` | `fc413312e8bc9e23ec0fd1a49bf7f263556e89db7583a7743126f47c0ab4a334` |
| `files.json` | `a0cf8eab443278f365bf7a6d21794e16505c1d7ba61b34aaf5955244727ab9f1` |
| `first-mismatches.json` | `e1a48d7ba4c636e3f198184f683174a69c28aa5e3ce238c6d9054a5d1ac8fc49` |
| `summary.json` | `4610a402dd0b5471038e2b577649d5b6ee09d2a446e51060b6cc060fbd04638a` |

## 真实客户端与提交边界

- `reference-probe/cancel-publication-final/result.log`（SHA-256 `37e14982593358aa864107bcb917b8f3cd10501f3a9c6dd8cd7b6208e98c1861`）：`mysql` 客户端于 6.020 秒断开，随后另一连接完成需独占写入的 DDL，表保持 262,144 行。重试成功，读回 524,288 行。定向故障注入在发布准备写完第一行时取消，验证 1317/70100、表与二级索引保持、重试和重开。已进入原生持久提交的结果依旧通过原有分类处理。
- 固定 MO `reference-probe/large-insert-mo-disconnect` 在约 0.061 秒及 0.161 秒关闭客户端后均观察到写入翻倍。缺少服务端提交阶段时间线，断连边界等价性为 `Unverified`；大批量耗时独立为 `Gap`。
- `reference-probe/protocol-standard-commands`（MySQL C 客户端 9.7.1）：`mysql_set_server_option` 的 0、1 和未注册值 2 在固定 MO 返回成功；文本多语句在初始、开启和关闭后三次均返回两组结果。候选拒绝该协议命令，也拒绝同一请求的第二条 SQL。两端连接随后均能查询原表。`COM_SET_OPTION` 和文本多语句是 `Gap`；预处理多语句独立验收。`reference-probe/set-option-packets.SR3AdABT/mo.tsv`：两种多语句握手标志下，选项 0、1、2 及缺失、过短和带尾随参数的请求均收到序号 1、`0000001208000000` OK，后续 PING 成功；SHA-256 `f2ceb6f68f706d3f7bb8e284c1bc10bb007b9feb1aaa07bbe2b18299f562c9bc`。冻结 `113f0de9…` 的同裁判 `reference-probe/set-option-before.JGt2cAIf/mors.tsv` 全部返回 `1235/0A000`，PING 保持可用；SHA-256 `1b446b21222fd3f1230d544f2120c78229f30add68bf35831cdc168185d4910e`。
- `reference-probe/set-option-packets.SR3AdABT` 用同一 C 客户端完成两种握手后发送原始命令帧：选项 0、1、2、零或一字节参数、额外尾随参数，均收到序号 1、包体 `0000001208000000` 的 OK，随后的客户端 PING 成功。参考源码 `handleSetOption` 对短负载和未注册选项构造错误，调用分支最终返回 OK；用实测确定对外包型。`mo.tsv` SHA-256 `f2ceb6f68f706d3f7bb8e284c1bc10bb007b9feb1aaa07bbe2b18299f562c9bc`。
- 同一探针中，`mysql_list_fields` 查全部字段、通配符或不存在的表时，固定 MO 一律产生客户端 2008/HY000；候选返回服务端明确的 1235/0A000。固定 MO 的现行 handler 保留命令入口，其旧列定义写入代码已注释。成功返回列定义的契约为 `Unverified`，观测到的诊断差异单独保留。`mysqlshow` 的表列展示在两端成功，固定 MO 还返回 Collation 和 Privileges 列；这是可见的列目录差异，单独记录。

## 单表有序 DELETE

冻结候选 `mors-alignment-ordered-delete` SHA-256 `24fd819c97c9b5f4555525419901b5a0e55cfdd790a205a1523d0c5ad81dec6b`，在组合候选上加入按序选行。37 项定向 Rust 测试通过，1 项既有忽略。`reference-probe/delete-ordered-final/basic.diff` 为空：真实客户端逐字匹配固定 MO 的过滤、多键排序、默认 NULL 顺序、LIMIT 0、参数化执行、二级索引读回、回滚、缺列诊断和无 LIMIT 删除。边界探针也匹配可见列序号、无效序号、显式 NULLS LAST、排序参数、标量子查询和临时表；固定 MO 的同一投影还可按隐藏行标识排序，候选返回 1235/0A000。

相同严格比较下，`ordered-target-delete` 为 294 匹配、24 差异、22 忽略、8 异常。第 99–100 行的删除和读回通过，首差移至第 125 行列存非主键自增。两轮客户端超时亦有变动，整体计数之差不单独归因于排序。`ordered-target-sort`（37/9/0/0）和 `ordered-target-sort-nulls`（129/3/0/0）的成功和失败报告均与组合候选逐字节一致。多表 DELETE（89/0/2/0）、UPDATE（159/9/17/0）、MIN（54/10/7/0）、MAX（214/12/2/0）和目录（34/0/0/0）同候选复验保持。

同一冻结二进制的全套 `alignment-9UgX0W3f-ordered-suite` 报告退出 1，72 个领域和 1,009 个文件都有编排记录。59,693 次实际比较为 **42,012 匹配、17,681 差异**，另有 1,078 忽略、29,921 异常；文件状态为 190 通过、511 失败、7 上游忽略、230 异常、71 缺执行覆盖。`dml`、`optimizer` 达到 90 秒预算（`-012`、`-031`），各有 49、21 份缺执行覆盖，另有 `function/udf.sql`。和基线相比有九份文件的计数变化，均在其他领域；定向 `delete.test` 保留为有序 DELETE 的证据。隔离补跑保留原套件统计。

同 SHA 的 `alignment-9UgX0W3f-ordered-isolated` 收齐 251 份含异常计数的文件：28 通过、222 失败、1 阻塞，隔离门禁退出 1。分类可重叠：60 份仍缺完整比较、219 份有比较差异、6 份有基础设施错误。`pessimistic_transaction/select_for_update.sql` 单文件 180 秒超时且无最终文件比较报告（子标签 `-109`）；日志到第 728 行，先前已有多个写入耗尽 6 秒客户端读取预算。6 份基础设施错误均在引擎停止之后报出；对应首条存储错误为快照恢复缺主键（`-148`、`-150`、`-191`）、冻结 SQL 和列定义不一致（`-038`、`-154`）、意外的二级索引条目（`-059`）。后续候选分开检验这些首差。`records.json` SHA-256 `36dd40bce989b0d55cc88994364862cdfd82c541140061ccbe0974527d6c3ce6`。

`alignment-9UgX0W3f-ordered-missing` 收齐原套件中 71 份缺执行覆盖的文件：13 通过、57 失败、1 阻塞，单文件回放均未超时。唯一没有比较的 `function/udf.sql` 全为注释或空行。此队列退出 1，保留官方 UDF 输入覆盖空白。

| 有序候选报告 | SHA-256 |
| --- | --- |
| `inventory.json` | `1f8a0da8dcec5e0b0d7865d5257bcba8e9177e0fca7cb104c58c7f81a4a4ed` |
| `domains.json` | `f5f31fdb0800e2bf4b9ad7b43777ba6691ce7c37b018ff6f363b7d46f1a554a9` |
| `files.json` | `81e48be2623fe6e5e3a62e19016dcb34e9535fdeca2aa63335dbc3891cdf6481` |
| `first-mismatches.json` | `9be5c12e09523b163cf8fb78d4b883486c33226c2281cf42e13ba7bd269e7d46` |
| `summary.json` | `fd6eebb9fcd478c1dbe7f5cc29e108dddb2de1e25e921c8276f4fd051991d1e9` |

## 多个自增列：固定 MO 对照

`reference-probe/multi-auto-increment` 固定了 `delete.test` 第 125 行和后续写入的行为。固定 MO 支持无显式主键的两个自增列，也支持自增主键和非主键自增列共存。两个计数器分别受显式输入和 UPDATE 推进，DELETE 与业务回滚保留已消耗的值，TRUNCATE 后从 1 重新开始。探针以二级索引读回 UPDATE 后的值。`mors-alignment-ordered-delete` 的两种建表均返回 1235/0A000，后续缺表错误属于连锁结果。固定 MO 的分配入口 `pkg/incrservice/table_cache.go::insertAutoValues` 依表和列逐一处理。

`reference-probe/multi-auto-increment-edge` 实测固定 MO 在 ADD COLUMN FIRST 后保留两列高水位；命名快照恢复原行后，两列下一值均为 10001。此命名快照分配策略与本地现有精确高水位恢复契约分开登记。普通唯一索引在插入重复值时保持原数据；参考诊断为 1062/HY000。

冻结实现 `mors-alignment-multi-autoinc` SHA-256 `e529f41788727a04b4fd006052dcc48295ef38598edf24aa1932d7a872615b44`。列存复用现有序列，含非主键自增列的写入走独占路径，避免按生成前的字面值估计唯一键。无显式主键有索引的快照恢复最初报 `missing primary key`；修复后以恢复块实际隐藏行号重建索引。48 项定向 Rust 测试通过，1 项旧格式读取测试按原条件忽略；覆盖序列和索引、快照恢复、业务回滚、重开及并发准入。`multi-auto-increment/candidate.diff` 为空。边界对照还发现三处差异：`LAST_INSERT_ID()` 参考 MO 为 2、本地为 101；快照后两列分别为 MO 的 `(10001,10001)` 与本地的 `(13,103)`；唯一键重复诊断 SQLSTATE 为 MO 的 `HY000` 与本地的 `23000`。恢复行内容、ALTER 后的高水位和唯一约束拒绝后的数据匹配。

| 官方原文件 | 修前匹配／差异／忽略／异常 | 修后匹配／差异／忽略／异常 |
| --- | --- | --- |
| `auto_increment/auto_increment.sql` | 274 / 47 / 0 / 0 | 321 / 0 / 0 / 0 |
| `auto_increment/auto_increment_columns.sql` | 113 / 173 / 0 / 0 | 278 / 8 / 0 / 0 |
| `dml/delete/delete.test` | 294 / 24 / 22 / 8 | 303 / 15 / 22 / 8 |
| `dml/delete/delete_multiple_table.sql` | 89 / 0 / 2 / 0 | 89 / 0 / 2 / 0 |
| `dml/update/update.test` | 159 / 9 / 17 / 0 | 168 / 0 / 17 / 0 |

原文件未变；修后标签为 `alignment-9UgX0W3f-multi-autoinc-{auto,columns,delete,multiple,update}`。DELETE 首差移到第 184 行批量自读取 INSERT，客户端等待满 6 秒。多列自增文件首差仍是第 62 行 BIGINT 越界诊断。

同 SHA 另复跑三份曾因恢复缺主键停止的官方文件：`snapshot/nonsys_create_snapshot_without_account.sql`、`snapshot/nonsys_restore_to_nonsys_account.sql` 均为 387/169/0/0，`snapshot/sys_restore_to_sys_account.sql` 为 381/178/0/0。子标签为 `alignment-9UgX0W3f-multi-restore-<文件名去扩展名>`。三份均越过原先的 `missing primary key`；首条存储错误分别移到第 644、644、658 行 `CREATE SNAPSHOT sp16 FOR ACCOUNT …`：`frozen SQL and column schemas differ`，后续连接访问被引擎拒绝。真实客户端最小复现 `reference-probe/index-ddl-snapshot-before` 在 `ALTER TABLE … ADD KEY` 后创建数据库快照触发相同错误；固定 MO 的 `reference-probe/index-ddl-snapshot-mo` 两次快照和读回均成功。

## 新隐藏行号批量 INSERT

冻结候选 `mors-alignment-hidden-insert` SHA-256 `ff7f68a0d77f73945ce5b292f903847389e7f23a77582020b198ef8a521449e2`。普通插入仅对本语句已持久预留的隐藏行号省去重复点查。7 项定向测试通过，1 项旧格式按原条件忽略，覆盖回滚、进程强杀、取消与索引。

`reference-probe/hidden-insert-ab` 的两轮真实 MySQL 客户端均从 8,192 行执行六次自读取 INSERT，读回相同的 `(524288, 1, 8192)`。第六轮从 9.173 秒降至 8.027 秒；每份二进制仅一次运行，仍超过官方客户端的 6 秒预算。

| 官方原文件 | 修后匹配／差异／忽略／异常 | 回放结论 |
| --- | --- | --- |
| `dml/delete/delete.test` | 304 / 16 / 22 / 6 | 首差仍为第 184 行客户端读取超时，另有 1 条同步命令基础设施错误 |
| `dml/delete/delete_multiple_table.sql` | 89 / 0 / 2 / 0 | 已执行的比较全部通过 |
| `auto_increment/auto_increment_columns.sql` | 278 / 8 / 0 / 0 | 首差仍为第 62 行 BIGINT 越界诊断 |

报告标签为 `alignment-9UgX0W3f-hidden-insert-{delete,multiple,columns}`；与全套统计独立。

## 索引 DDL 后的命名快照

冻结候选 SHA-256 `1bd2b06121b8050789f82eca43cb5010fc3bca650a5651f81996a87ce4ba9a22`。`reference-probe/index-ddl-snapshot-final` 的 MySQL 客户端输出与固定 MO 对照逐字一致；进程重开后读回两代快照，恢复数据库并通过 `SHOW INDEX` 核对索引。Rust 定向测试另覆盖可按索引定位的冷块、热行、事务内删索引并修改数据后的回滚、历史唯一键的恢复。SQL 成员与物理代次分别冻结，格式保持 v88。

三份原始 SQL 使用同一候选、固定测试器和严格列元数据比较；以下省略标签前缀 `alignment-9UgX0W3f-index-snapshot-`：

| 文件 | 匹配 / 差异 | 原阻塞断言 | 首个剩余偏差 |
| --- | --- | --- | --- |
| `nonsys_create_snapshot_without_account.sql` | 463 / 93 | 第 644 行建 `sp16` 成功 | 第 48 行不能历史读取 `mo_catalog.mo_tables` |
| `nonsys_restore_to_nonsys_account.sql` | 463 / 93 | 第 644 行建 `sp16` 成功 | 第 48 行不能历史读取 `mo_catalog.mo_tables` |
| `sys_restore_to_sys_account.sql` | 447 / 112 | 第 658 行建 `sp16` 成功 | 第 2 行 `CREATE CLUSTER TABLE` 不支持 |

三份 tester 均退出 1；无官方忽略、异常、漏报、未执行、超时或基础设施错误。`snapshot-index-check.exit` 为 0，完整 `make check` 通过。`snapshot-index-crash.log` 记录表、库、账号、集群四级恢复各四个故障位置，16 项真实 SQL 服务进程强杀通过；普通构建恢复后和冻结二进制逐字节一致。真实断电和满盘仍未核实。

## 暂存事务中的重复主键

冻结候选 SHA-256 `5de870e49851ff6f310d2bcdf7347e440e02370957504766063fd85dc08e98a6`。`staged-primary-red.exit` 为 101，同事务同主键、同普通索引值触发 `unexpected secondary index entry`；`staged-primary-green.exit` 为 0，W3A 18 项通过。`staged-primary-check.exit` 为 0，完整 `make check` 通过。`reference-probe/index-duplicate-final` 用真实 MySQL 客户端收到一次 1062/23000，COMMIT 保留首条记录，同一连接继续查询，进程重开后仍读到首条记录。

| 文件 | 修前匹配 / 差异 / 忽略 | 修后匹配 / 差异 / 忽略 | 结果 |
| --- | --- | --- | --- |
| `optimistic/atomicity_1.sql` | 47 / 42 / 34 | 55 / 34 / 34 | 第 124 行返回重复键，第 125 行 COMMIT 成功，第 126 行读到首条记录；清理成功 |
| `pessimistic_transaction/flush.test` | 31 / 4 / 0 | 31 / 4 / 0 | 既有结果保留 |
| `auto_increment/auto_increment.sql` | 321 / 0 / 0 | 321 / 0 / 0 | 完整通过 |

标签前缀 `alignment-9UgX0W3f-staged-primary-`，原子性修前标签为 `before`，其余标签为 `{before,final}-<文件名去扩展名>`。所有既有成功语句保留，修后无异常、超时、漏报、未执行或基础设施错误。原子性文件首差仍为第 11 行显式事务内复合主键建表。固定 MO 默认悲观模式保持首条记录，重复键的 SQLSTATE 为 HY000；固定 MO Optimistic/SI 模式允许该输入提交两条同主键记录。这两项兼容差异仍开放。

### 同候选 72 域集成回放

`alignment-9UgX0W3f-staged-primary-suite` 冻结 SHA 与上述一致，72 域与 1,009 份官方输入和结果摘要齐备。原测试器套件退出 1；42,765 匹配、17,225 差异、1,078 忽略、29,624 异常语句。191 份文件通过、508 失败、7 上游忽略、232 异常、71 未执行。`metadata` 两份文件仍 34/34；`dml` 和 `optimizer` 仍触发 90 秒领域预算。日志分别记录 DELETE 自读取批量写入及 optimizer 大批量 INSERT 触发 JDBC 6 秒预算。

与 `alignment-9UgX0W3f-publication-suite` 同输入逐文件比较见 `staged-primary-suite-file-diff.json`，SHA-256 `7f693e25dc0b69bcea67170ab833ec20eb467baf3b50d610c9a49efccad6f20a`。上次 `function` 未完成本次产出报告；96 份原未执行文件转为通过，2 份原失败文件转为通过，93 份保持通过。唯一从通过转为失败的是 `operator/in_range_operator.sql`，第 522 行百万条 DECIMAL 批量插入超过固定 JDBC 预算，随后四条查询差异；同 SHA 单文件隔离重跑恢复 368/368。该性能边界仍开放。套件中原子性与三份快照目标文件仍有上游命令/前置状态引起的异常，定向通过项不并入集成计数。

同 SHA 单文件隔离：`checkpoint.test` 30 匹配、2 差异、2 忽略；`associative.sql` 10/7；`explain_index.sql` 37/32；`func_mo.sql` 36/7。四份单文件无超时、异常或基础设施错误。领域内 `func_mo.sql` 的 44.306 秒连接空闲失败已另外通过固定 MO 和真实客户端定位到 `wait_timeout` 差异。

同 SHA 对原套件的 71 份未执行文件逐个补跑，全部原输入和候选摘要通过核对，队列审计退出 0。独立结果为 14 通过、56 差异、1 阻塞，合计 4,172 匹配、1,313 差异、101 忽略、24 异常；单文件预算下无运行器超时或基础设施错误。唯一无 SQL 比较的 `function/udf.sql` 为 162 行注释或空行，官方 tester 也报告 0 条。仍有 10 个文件含异常项；统计保留在补跑记录中。`staged-primary-unexecuted.json` SHA-256 `ed08b06d9016bef72c685ba8f9f77903a9bfb8a5db2fc1b60d0ccf9efd592cc4`。

同 SHA 的 `alignment-9UgX0W3f-staged-primary-suite-isolate` 收齐原套件的 253 份含异常计数的文件：29 通过、223 失败、1 阻塞，原队列退出 1，证据审计退出 0。已比较的断言为 22,928 匹配、8,199 差异、509 忽略、2,091 异常；53 份仍有异常计数，219 份仍有比较差异，基础设施错误和结果解析诊断均为 0。`pessimistic_transaction/select_for_update.sql`（子标签 `-112`）达到 180 秒单文件预算， tester 退出 143，缺最终比较报告；最后记录到第 728 行，前面已有 JDBC 读取超时。该独立队列不回填集成计数，也不与 71 份补跑合并。`records.json` SHA-256 `2a0f379cbdcb02c3ef3c7c180ac492b8e14c349afceca3e80ad60f4a76660c60`。

## MySQL 会话空闲时限

冻结 `mors-alignment-idle-final` SHA-256 `bb63ed11a804e3bed90d155cd68ccc2e987e78181622419d728b76afa8749ec4`。`idle-final-check.exit` 为 0：清单、格式、Clippy、桥接恢复特性检查、1,967 项 Rust 测试（60 按原条件忽略）、Go race、vet 和普通服务版本均通过。

`reference-probe/idle-final/` 的真实 `libmysqlclient` 比较握手交互位、变量值、客户端字段定义、会话赋值及诊断。二进制 PREPARE 的错误码与 SQLSTATE 相同，比较只规整该条解析提示；原始 `client.tsv` 仍保留实际消息。2 秒空闲连接在 3 秒后已断，另一交互连接仅修改自己的 `interactive_timeout`，跨 33 秒仍可查询。双 MySQL 客户端的真实锁等待跨过 1 秒空闲阈值，在 1.460 秒成功完成并提交，读得 6。Go 的真实断连测试验证未提交更新回滚、后续连接可再写；定向覆盖首字节之后的收包预算和执行完成后的响应写期限。固定 MO 在全局 `interactive_timeout=7` 的另一隔离配置中验证交互初始化为 7；候选用 Rust 测试覆盖两个初值不同的分支。

三份原文件沿用严格元数据比较，无超时、异常、未执行、解析或基础设施错误。`idle-final-row-audit.tsv` SHA-256 `54fccc0c2050da035d8078bbfc65ca240367a2833b9a6afffe06baa4d429a139`，记录超时变量的原始行号和结果；三份均无新增失败行。

| 原文件 | 修前匹配／差异 | 冻结候选匹配／差异 | 说明 |
| --- | ---: | ---: | --- |
| `system_variable/system_variables.sql` | 49 / 126 | 83 / 92 | 会话设置、读取与边界断言通过；第 43、45–48 行的全局变更和依赖断言保留差异 |
| `system_variable/system_variables_new.sql` | 31 / 109 | 43 / 97 | 会话设置与重读通过；第 25、26、29、30 行的全局变更和读回保留差异 |
| `function/func_mo.sql` | 36 / 7 | 36 / 7 | 单文件对照取上一冻结初版；差异行集合一致 |

同 SHA 原 `function` 域回放 `idle-final-function-domain`：231 份输入，10,779 匹配、3,893 差异、225 忽略、1 异常、1 无执行记录，tester 退出 1，域未超时，基础设施与解析错误均为 0。`func_mo.sql` 仍为 36/7，修前 `staged-primary-suite-019` 的该文件空闲 44.306 秒后清理断连消失。域摘要 SHA-256 `5085c5fff26cb7eb8fd4f04f139608b0a733a227e8a8690ad83a4cd2533d0c19`；整域计数按各次回放独立保留。

## 锁定读的首个独立阻塞

`select_for_update.sql` 第 115 行锁定 `c1>1 AND c3<70` 命中的 2、3 两行；第 118 行另一会话的 UPDATE 按 `c3=70` 查到第 4 行，固定 MO 应允许在持锁会话提交前写入。`reference-probe/lock-filtered-range.*` 对照同版 MO 和空闲时限初版候选：非主键谓词 UPDATE、未命中的主键 4 的 UPDATE、插入主键 7 在 MO 均约 5 毫秒完成；mors 三项均等到持锁方回滚。两端对实际锁中的主键 3 的 UPDATE 均等待，并在释放后正确读回。固定 MO `pkg/sql/plan/query_builder.go` 将锁算子放在 WHERE 与子查询改写之后；`pkg/sql/colexec/lockop/lock_op.go::performLock` 消费该批次的主键列。本地 `row_lock_sql::bounds` 仅保留主键的必要范围，无法排除另一谓词过滤掉的键。此项继续按锁后同一事务读位点、取消和原子性验收。

`reference-probe/lock-filtered-refresh.ksGgPn2w` 补测三个真实客户端：持锁事务将主键 2 改为不命中、将主键 4 改为命中，等待方在提交后读到 3、4，第三个客户端更新 4 等到等待方回滚。持锁方能读到自己的未提交匹配行。空的带非主键过滤范围和空的纯主键范围均允许另一连接插入。修前 `reference-probe/lock-filtered-before-refresh.TwHy4qSQ` 的刷新、实际冲突与读己写一致，两个空范围均阻塞插入。记录 SHA-256 分别为 `577bb0f470f006cda2a16f38545456a25cfb3658b4b1367648c9df87d7be6f92`、`2d1f5494d6141e76dc6b92cfb7d98d10084a097e571819566f9f958566a9b4e0`。纯主键范围和缺键等值仍各自验收。

冻结实现 `mors-alignment-lock-filtered` SHA-256 `c2202f503662f1e1a34fd8dbedbc4240ace725d17d37ab8c1e150244fd1fb2ec`。新增测试在修前对未命中的主键 4 和等待后退出结果的主键 2 都复现 1205；修后 `row_locking`、`select_for_update`、`w3a_acceptance` 共 56 项通过，覆盖语句部分加锁超时后释放、先前锁和私有写入保留。`reference-probe/lock-filtered-final.AkAlAOXm` 的真实客户端差分中，按值更新、按主键更新和插入都在释放前约 2 毫秒完成，实际命中行等待后正确更新。快照重验、空过滤范围和读己写与固定 MO 一致；纯主键空范围仍有差异。`range.tsv` SHA-256 `f32e1f9f57bd9909f0a54afb58d0f60efaa206eff164900934d480e3a2e25285`，`refresh.tsv` SHA-256 `b9961ef3a7de85b7cc2fa79986a1e00ffe2894acb75544e98761b9860c9d3dd0`。

同 SHA 原 `select_for_update.sql` 回放越过第 118、127、169 行，三行无 JDBC 超时或执行失败记录。首个 JDBC 超时移至第 204 行：`su_02` 无显式主键、带唯一索引，第二会话的无冲突插入仍被阻塞。文件随后还有其他锁形状触发的超时；180 秒试次退出 143，未生成完整比较报告。摘要 SHA-256 `e076d94fcfd1d57f2c1f33962fc746c8caf90f5a0e3c09ee29820922f19bb67b`。

`reference-probe/lock-hidden-unique.2FIY4Cxa` 独立复现无显式主键、带唯一索引的表：固定 MO 允许不相关插入和更新，不需要等待即拒绝已有索引值（1062），实际命中行更新等待。冻结 mors 的四条操作均等待，释放后数据与错误码相同。`mo.tsv`、`mors.tsv` SHA-256 分别为 `b95ee586d02246ff32ca8414eae15a32ac0a0fd8556ab668293474f72b20c7bd`、`63fec76b7f3749b27abc3343a27eafe266cb7983c001ae99edb4361417c802b3`。本地 `row_lock_sql::candidate` 对缺单主键的表走全局排他，显式事务的相应写入还会退出暂存路径；需要从同一行身份、唯一键冲突和提交准入一起收窄。

### 隐藏行锁与普通自提交 INSERT

`lock-hidden-insert-before` 在新回归的首条无冲突插入稳定复现 1205。集成冻结候选 `mors-alignment-lock-hidden-insert` SHA-256 `113f0de9a7782d3a18fd4fb81146da746d6f75789e83d94919d02759655276af`。固定 MO `pkg/sql/plan/build_insert.go:329–334` 将隐藏主键排除在用户 INSERT 列外；本地锁定读消费已有列存隐藏行键，普通单行自提交 INSERT 复用普通索引键和现有行号预留。57 项定向 Rust 测试、Clippy、inventory 和构建通过。测试覆盖两条唯一列为 NULL 的插入、已有唯一键的 1062、DDL 等待及最终行集。

真实 MySQL 客户端 `reference-probe/lock-hidden-insert-final.VgwVTkxm/mors.tsv`：不冲突的插入在释放前 1 毫秒完成，重复值在释放前 3 毫秒返回 1062，锁定行的 UPDATE 等待后读回正确，与固定 MO 一致；不相交 UPDATE 仍等待。记录 SHA-256 `922e0accbeb64f94841f431e4f5d645c41ebeb6836dcbc8795b38f19505e2aae`。同目录 `reopen.tsv` 在重开后读回全部五行，对已提交的唯一值继续返回 1062/23000，候选行集保持原样；SHA-256 `fdd0c82a4ec65c53d7e6001b28a5b9bacfa78551ccca3179541142d32e56466b`。显式事务无主键写入与复杂谓词留待后续子范围。

`reference-probe/lock-hidden-update.wfiCuHrU` 复现后续第 271、280 行：固定 MO 在锁定读持锁时，立即完成过滤掉的 k=60 的 UPDATE，以及把另一未命中行的唯一键从 20 算为 120 的 UPDATE；冻结 mors 均等待。真正命中的 k=50 在两端均等待，释放后的三条读回一致。`mo.tsv` 与 `mors.tsv` SHA-256 分别为 `c8c16298616b76b9c2a4149f68782dab5118cc050308e073a03494fb3cab5d49`、`30c7fc683b263fa9f110da86078e8ba02c1e0c5ac802b1d2655c0e4fc389add9`。

原文件 `alignment-9UgX0W3f-lock-hidden-insert` 完成报告：535 匹配、57 差异、38 忽略、13 异常，测试器与运行器退出 1，无整文件超时、基础设施错误、解析错误或未执行记录。第 204 行插入及第 205 行读回进入严格匹配；首个 JDBC 超时移至第 271 行，之前的 118、127、169、204 行均无超时或执行错误。摘要 SHA-256 `28df9f928cdff51aa333240680963d6e9f59c1b3ebedfb26e32c51156b5e6eaf`。同一前后 SHA 的两份原文件守护均无超时或异常：`fake_pk/fake.sql` 保持 11 匹配、10 差异；`pessimistic_transaction/unique_secondary_index.sql` 保持 411 匹配、14 差异、9 忽略。两份用例的成功、失败与首差文件均逐字节一致。

`lock-filtered-check` 运行中加入了下一切片的修前测试；Cargo 编译了该新测试，退出 1，唯一失败为预期 1205。组合候选独立执行 `lock-hidden-insert-check`：108 项 Python、格式、严格 Clippy、restore feature 编译、1,971 项 Rust（60 项忽略）及 release 构建通过；`cmp` 确认构建与冻结二进制一致。`make check` 退出 1，唯一失败为网关 `TestDisconnectedWriterReleasesTransaction/active-delayed-fin` 超过一秒，阻断内置 vet/version 步骤。同一原生静态库的 `lock-hidden-insert-go-recheck` 保留原断言，以 `-p=1 -parallel=1` 重跑全量 Go race、vet 和版本检查，全部退出 0；延迟 FIN 后 DDL 和 INSERT 用时 832.46 毫秒。记录两次结果；完整聚合命令仍无绿色记录。

`reference-probe/lock-next-shapes.gpW4Ygjf` 独立验证三个较后的形状：持锁期间，固定 MO 允许无主键表对未命中行执行字符 `LIKE` UPDATE、按二级索引 `IN` 锁定读之外的主键 INSERT，以及空主键 `BETWEEN` 内的 INSERT（分别约 5、4、5 毫秒）；冻结 `113f0de9…` 全部等待到释放，最终读回相同。`mo.tsv`、`mors.tsv` SHA-256 分别是 `0deeddc7fc22ba81d60a6064c7932cbbc8e4562768e5243d418bf8a8c99a4834`、`9bf95840d92fd5c51c834ef272f2cbe8ef8163a86809c4afc062d1c4cdeb26c5`。前两项对应原文件第 344、357 行；空范围另用隔离合成表验收。

### 隐藏行过滤锁与自提交点 UPDATE

`lock-hidden-update-before` 在第 271 行同形的未命中 UPDATE 上复现 1205（退出 101）。修复使用已有隐藏行键、DML 赋值转换和索引规范前缀；取得原生写许可后，使用写事务视图重验键集。失配时先释放原生事务与锁，再以剩余预算重试。有界扫描最多 65,536 行，当前 UPDATE 细粒度锁只准入零或一条命中行；其他形状保守排他。`lock-hidden-update-directed` 的 34 项行锁、6 项锁定读和 11 项隔离测试通过。`lock-hidden-update-v4-revalidation` 的两项单测通过，其中过期的空锁计划会重验并等待新命中的隐藏行；释放后可重新取得锁并写入。格式、Clippy 与 inventory 通过。

普通 release 冻结候选 `mors-alignment-lock-hidden-update` SHA-256 `58dfd308cf84ac49b8cdcbac7fb3acd042caef112441485e53160488cd717eeb`。真实 MySQL 客户端 `reference-probe/lock-hidden-update-final.QNhrruC1/mors.tsv` 的等待分类与读回和固定 MO 完全一致；过滤掉的行更新约 2 毫秒，计算唯一键的更新约 1 毫秒，两者均在释放前完成；锁中的行等到释放后成功。该表 SHA-256 `83f7622cdb06b658978b99a4cc45949b25a27debbdee151cfad3003a97f40d7c`。`reopen.tsv` 读回四行，索引可查新值 120、旧值 20 无匹配，SHA-256 `5d9256f899343e05c52f5da047f5829c49be93a9368f9c3ead428ca0bab9801e`；重开重复插入返回 `1062/23000`，记录 SHA-256 `ecbd75318acd0b36fad047ee67734fa04fecb892db210e1916a8a744ed384a12`。

原版 `select_for_update.sql`（`alignment-9UgX0W3f-lock-hidden-update-select_for_update`）完成 643 条裁判：544 匹配、50 差异、38 忽略、11 异常；相对上一冻结候选增加 9 匹配、减少 7 差异与 2 异常。第 271、280 行 UPDATE 及相邻两条读回都匹配；首个 JDBC 超时移到第 344 行字符 `LIKE`，其后还有第 357、451、461、503、698、722、906、920、969、994 行。测试器退出 1，无整文件超时、解析或基础设施错误，也无未执行。主报告摘要 SHA-256 `769a3bebc90f2b738d38316ca62b52d0b9bb0411e4f1fdca56282e4aca65ef59`。守护 `fake_pk/fake.sql` 11 匹配／10 差异、`unique_secondary_index.sql` 411 匹配／14 差异／9 忽略，各自前后的 `success.txt`、`error.txt` 与 `first-mismatches.json` 全部逐字节一致。

`lock-hidden-update-check.log` 的 Python、格式、严格 Clippy 和恢复特性检查通过。Rust 阶段在 `string_functions_bound_results_reject_unimplemented_conversions_and_persisted_views` 因栈溢出中止，`make` 退出 2，未进入 Go；之前结束的 137 组共 1,760 通过、49 忽略。同一 Rust 测试二进制独立复现退出 134；3 MiB 栈的诊断对照通过。`lock-hidden-update-stack-lldb.log` 显示合法的平衡加法表达式在标量求值中，每层括号递归保留一个通用求值器栈帧。

### 隐藏行过滤锁的前缀 LIKE 与表达式栈

`reference-probe/lock-like-before.TWU95Rut/mors.tsv` 校验上一冻结 SHA 后再次复现第 344 行同形 UPDATE：候选等待约 1.114 秒直到放锁；固定 MO 在放锁前约 5 毫秒完成。修前 Rust 反例 `lock-prefix-like-test-before.log` 也返回 1205。候选将短字面前缀 LIKE 接入隐藏行有界扫描，仍由共享表达式求值器决定匹配并在原生执行视图上重验键集。现有字符表达式与全文过滤共用的标量入口迭代剥离括号，消除每层括号的通用求值器栈帧；SQL 深度限制和 Rust 测试线程栈设置保持原样。`lock-prefix-like-v2-directed.log` 的 97 项定向测试全通过，包括默认栈下原失败用例、全文布尔上下文、空匹配与 NULL、索引读回、多行和非前缀回退。

冻结 `mors-alignment-lock-prefix-like` SHA-256 `4f6d9f4c2d10151f3b90e39580ae3060a56e10fc87e028c8431255859ab7ef83`。真实 MySQL 客户端在放锁前约 3 毫秒完成目标 UPDATE，读回与固定 MO 相同；二级索引 `IN` 和空主键范围探针仍等锁。`reference-probe/lock-prefix-like-final.Z2JGFjId/mors.tsv` SHA-256 `b1211c197acb4557876ee360a8e7dc0ca5e945eb03cf70bc2e477296a81efb73`；重开后四行和唯一索引点查保持正确，`reopen.tsv` SHA-256 `72dbfbf0e4d45a7598fd71ce0f0812e78cdcb65c30a630ed2186845ee8783f2e`。

`reference-probe/stack-sql.6FaZWQPy/mors.tsv`（SHA-256 `80d90ea579dba319867cae2e2950d04fbfb0907f6569ca205cfd2865248d4be5`）以真实 MySQL 客户端验证 62,000 字节列上的 70 项平衡表达式返回 1037（4 MiB 结果限额），140 项线性表达式返回 1064（深度超过 128）；同一连接随后成功执行 `SELECT 1` 和行数查询。

同冻结候选的原版 `select_for_update.sql`（`alignment-9UgX0W3f-lock-prefix-like-select_for_update`）546 匹配、49 差异、38 忽略、10 异常；第 344 行 UPDATE 和第 345 行读回均进入严格匹配，既有成功条目无丢失，首个 JDBC 超时移到第 357 行。测试器退出 1；五个原文件均完成，0 整文件超时、解析和基础设施错误、未执行或未报告。主摘要 SHA-256 `bdb7e5297027f0e089eb2240e2f42f5cae39fcdd7e465fb1cdf568190ce76325`。`fake_pk/fake.sql` 11/10、`unique_secondary_index.sql` 411/14/9 忽略、`func_like.test` 42/6、`func_string_concat_ws.test` 53/0，四份守护的成功、失败和首差文件逐字节一致。

`reference-probe/secondary-in-plain.owa2TFoE` 与 `secondary-in-before.9Qcc4REi` 复现第 357 行同形锁定读：固定 MO 允许不同主键的插入和未匹配行更新，包括新行沿用已匹配的非唯一索引值；mors 三项均等锁。命中行更新及空结果期间的索引 DDL 在两端均等待。两份 TSV 的 SHA-256 分别为 `e95b190ab485ef9e80ea08f7e82c745d96eb716c9fc05211b90143594edf1978` 与 `3d7390011e31a862fc0f0c0e4e86b0de523aacaee0a4b5d88a28c8536d71c63b`。另一个查询差异留存：固定 MO 对 `k IN (50,70,NULL)` 在普通 SELECT 和锁定读均返回重复及不匹配行；增加重复 `50` 后结果恢复到四个匹配主键。mors 两种形式均返回四个匹配主键。此变体的对照已复现，仍需追优化器与 NULL 语义；后续锁准入先聚焦原版无 NULL 的整数列表。

固定 MO 的普通二级索引计划在 `pkg/sql/plan/apply_indices.go::replaceNonEqualCondition` 可将 `IN` 改写为 `prefix_in(serial(...))`；`func_builtin.go::BuiltInSerial` 为空项写入带 NULL 标志的空字节，`func_prefix.go::implPrefixIn::init` 读取右侧字节并压缩前缀。`reference-probe/secondary-in-null-plan.r2WLstF8/mo.tsv`（SHA-256 `427409b6269ba2f989c86ba16031b53cf99c60945474b60e0a234bf7a752bc69`）的 `EXPLAIN VERBOSE` 确认两个含 NULL 的索引变体均走 `Index Table Scan` 和 `prefix_in`；删索引后走基表 `in`，`IN (50,70,NULL)` 返回 `1,3,9`，还遗漏了值为 70 的主键 2。这些差异均留在查询语义缺口；重复和漏行的具体产生阶段尚待验证。

另外用隔离实例中的无二级索引合成表对照：固定 MO 允许未命中更新及带匹配值的新主键插入；它会等待空 `IN` 及空主键范围合取读上的表结构变更。冻结 mors 的前两项等锁；其空 `IN` 会挡 DDL，而已有细粒度空主键范围让 DDL 提前完成。证据为 `reference-probe/secondary-in-heap-probe.JVbk7gjV/mo.tsv`（SHA-256 `e425146229b2174d48e4a9d56e315ea6dd6e8193bf15cb05591552f7b9ca5611`）和 `reference-probe/secondary-in-heap-before.sY1Rg4As/mors.tsv`（`13dec7e75767fe59f529cb0d6f8fe89462cb2a5cdd1828342b13f99b9012fea6`）。

### 有界整数 IN 与空结果 DDL

两项 Rust 修前测试分别证实：第 357 行同形 `IN` 阻塞不相交 INSERT，已有的过滤主键范围在零命中时允许 DDL 越过事务。候选复用正常标量求值、既有行键与锁后重验，给有界过滤锁共用的结果加意向锁。准入为本租户单整数主键列存表、非主键整数列及 1–16 个有符号整数字面量，覆盖有无二级索引。扫描与锁键上限沿用 65,536 行和 1,024 个键。含 NULL 或其他谓词保持原回退。第一轮 Rust 用例另遇负字面量 INSERT 的既有排他分类；定向复验用原已支持的正值 INSERT 保留同索引值、不同主键的断言，`IN` 自身仍测试负值和重复值。`secondary-in-v2-directed.log` 55 项全过，含空结果 DDL、回滚、暂存私有行、索引读回与 NULL 回退；格式、inventory、空白检查和正式构建通过。冻结 `mors-alignment-secondary-in`，SHA-256 `d426e9f4d06f9942cc54ae7b25068c1ca0d322da51014e5a3d8a1f81745eee37`。

真实 MySQL 双连接与固定 MO 比对通过：有索引时，不相干 INSERT、沿用已命中非唯一索引值的新行 INSERT、未命中 NULL 行 UPDATE 均在释放锁之前完成；命中行 UPDATE 和空集索引 DDL 等待。无索引的四个对照（包括过滤主键范围空集期间的 DDL）逐字节一致。重开后两表共 13 行与预期相同，NULL 及重复字面量响应与上一 mors 候选逐字节一致。证据 `reference-probe/secondary-in-final.8iuZw9sz/`：`mors.tsv` SHA-256 `22cf3482d1f1433fe2da89e07ccf411a9aba806cfd62e662ef2c2bb91555d074`，`reopen.tsv` SHA-256 `553fd1526b4372112440f8b44c70136d093a3999243dff460f8ee84d225a5913`。

原版 `select_for_update.sql`（`alignment-9UgX0W3f-secondary-in-select_for_update`）共 643 条，552 匹配、44 差异、38 忽略、9 异常；净新增 6 条匹配，包含第 357 行 INSERT 及第 358 行读回，既有成功条目全部保留。首个 JDBC 超时移至第 451 行。`fake_pk/fake.sql` 和 `unique_secondary_index.sql` 的成功、失败和首差文件与上一候选逐字节相同；三份原文件报告均无整文件超时、基础设施或解析错误、未执行、未报告。三个 tester 进程均退出 1（仍有差异），前后对照脚本退出 0。锁文件摘要 SHA-256 `ebea87a552d3f2d84df73c64b8183ba7cae0f31c4c5e543ab700917883622e69`。

同冻结产物通过完整 `make check` 与 `cmp bin/mors`（`secondary-in-v2-check.exit=0`）：Python 108 项，Rust 183 组 1,975 通过、0 失败、60 既有忽略，Go 五包 race、vet、版本和冻结 SHA 校验通过。另以同一原生库和 ABI 头在 Go 默认并行配置下复跑五包 race 全过（`secondary-in-go-default.exit=0`）；七种断连均守住 1 秒，延迟 FIN 为 852.770 毫秒。单包默认配置三次分别为 662.382、759.099 和 659.845 毫秒。历史失败的精确阶段仍未归因。

### 后续二级索引 BETWEEN 的对照

同一冻结 mors 与固定 MO 的双连接对照 `reference-probe/secondary-between.rINLsCOt`：在 `k BETWEEN 10 AND 30 FOR UPDATE` 锁定一行后，固定 MO 允许第 451 行同形 INSERT 和第 461 行同形显式事务 UPDATE 在放锁前完成；mors 两项均等待。命中行的 `LIKE` UPDATE 在两端均等待，显式事务回滚后保留原值。`mo.tsv` SHA-256 `54dee2c289071c5e24848903fa7d2471df92eb4d2c15bd0bac9c72ee2074b332`；`mors.tsv` 为 `e78ad9be8316c2554f9b7b788b4528a782799cdd4cafb0722f10d65dee2670c8`。冻结 `d426e9f4…` 上的 `reference-probe/secondary-between-after-in.TLrfTnUn/mors.tsv` 与前一 mors 输出逐字节相同。分别检查锁定读按结果行加锁，以及显式 UPDATE 如何约束其写入行集。

独立锁隔离探针 `reference-probe/secondary-range-isolated.YDEF69pL` 用已经通过的 `IN` 持锁，固定 MO 的不相交显式 `UPDATE ... WHERE k>=130` 在释放前完成；冻结 `d426e9f4…` 等待。命中行的显式更新在两端都等待。固定 MO 还允许带符号整数 `BETWEEN` 下的不相交插入，以及空纯主键 `BETWEEN` 和空主键比较合取下的插入；同冻结 mors 均等待。更新事务自己的索引读回、其他连接不可见和回滚复原均通过。`mo.tsv`、`mors.tsv` SHA-256 为 `5ee40a6ec2b3e93661db843a351d41aff3b0a7ba0a6c33de5cba015150e8619b`、`e2e5d916d59dfe87a5e6a587a19349d8b9413b1e796af4e72345bf600a540f5d`。

固定 MO 的独立 DDL 矩阵 `reference-probe/secondary-range-ddl.QLVgv4l1/mo.tsv`（SHA-256 `013e69fdc591bc779a141a87dc3e81f31f401eb383018c95bc55e220e3b45a54`）区分了结构变更类型：空二级索引 `IN` 和 `BETWEEN` 都挡删索引，加列和 TRUNCATE 可继续；`BETWEEN` 命中时三种 DDL 都等待。空主键比较合取也挡三种 DDL。`mors` 现有逻辑意向锁对排他操作统一保护，空结果时分辨 DDL 类型的行为仍需单独对齐。

本批复用读已提交暂存事务的过滤行锁和锁后重验。单整数主键列存表的非否定、字面量 `BETWEEN` 锁定读按实际命中主键加锁；暂存 UPDATE 在无唯一索引、无外键、无生成值、无向量、赋值与谓词均符合有界条件时锁住实际写入行。三个 Rust 修前用例均返回 1205，分别发生在不相交 INSERT、不相交显式 UPDATE、以及锁交接后已经移出匹配集合的旧行上（`secondary-range-red.exit=101`）。修后行锁 39 项、事务隔离 11 项全过，覆盖等待后进入和移出谓词的行、私有索引读、外部隔离、失败语句后继续执行和回滚。正式构建冻结 `mors-alignment-secondary-range` SHA-256 `d8e6afaad14c9a2e38180111d7a29b5fcb4cbe1c4b627e8ddbacc5b94c57637d`。

同冻结候选的 `reference-probe/secondary-range-final.dFt0vBCs/mors.tsv` 与固定 MO 的第 451/461 行同形探针逐字节一致，命中行的 UPDATE 仍等待。隔离探针还确认空主键 `BETWEEN` 允许插入、空二级索引 `BETWEEN` 挡删索引、显式 UPDATE 自己的索引视图和外部连接隔离正确。空纯主键比较合取仍挡插入，空二级范围仍挡加列及 TRUNCATE，保留为缺口。真实客户端提交后两个新索引键均可查，两个旧键均为空，重开逐字节一致（`committed.tsv` 与 `reopen.tsv` SHA-256 `cccc39ca95f42bdbd12ab1a607d413e6be3fa462c466a8e148af196a4a8eaeb2`）。

原版 `select_for_update.sql`（`alignment-9UgX0W3f-secondary-range-select_for_update`）在 643 条中达 557 匹配、41 差异、38 忽略、7 异常；新增 5 条匹配，含第 451、461 行和三条读回；上版成功全部保留。首个 JDBC 超时移至第 503 行。`fake_pk/fake.sql`（11/10）和 `unique_secondary_index.sql`（411/14/9 忽略）的成功、失败和首差文件逐字一致。三份官方输入、严格元数据比较、清理补丁和隔离设置与上版相同，无整文件超时、基础设施或解析异常、未执行或未报告。锁文件摘要 SHA-256 `f696b8657bf78be0a4d4c6aaeacdc5ce66260c1647a07301517e068c0ab1de3b`。范围冻结的 `make check` 通过 108 项 Python 测试、Rust 183 组 1,978 通过／60 忽略，Go 阶段在 `active-delayed-fin` 一项触发原有 1 秒断言并退出 1；该次门禁后单独核对 `bin/mors` 与冻结产物逐字节一致。同一原生库的 Go 默认并行五包 race 已通过；七种断连均满足 1 秒断言，延迟 FIN 557.028 毫秒（`secondary-range-go-default.exit=0`）。

### 延迟断连的写锁释放

`disconnect-range-phase.UxAwi7EY` 复用冻结范围候选的原生库及 ABI。三轮无采样的延迟 FIN 测试均通过（786、971、735 毫秒）；跨断连的三轮采样中两轮触发 1 秒断言，一轮通过。两个失败样本的在途原生写线程停留在 `execute_persistent_write → execute_with_columns`，主要在释放 `Vec<(String, Option<Vec<u8>>)>` 和 SELECT 输入行的堆分配，写许可随语句结束和会话关闭释放。`trace-1.txt`、`trace-3.txt` 的 SHA-256 分别为 `b22cc83e40f98a05dae37e73ffc87fcb8f2ae3dbf5fa2926962d7b12b97ee824`、`10a136e77900617b388682bda7523575fc9a4849dd84e5375138c6eddf31234c`。保留原 1 秒阈值，固定语句和连接关闭流程。

`mors-alignment-disconnect-compact`（SHA-256 `eec6f5c37e210b47b8fba152e6d4ac56a196290f13a1e38bed41da7f5a36ca2c`）在 INSERT SELECT 转换时检查取消并移交已有值；隐式全列输入复用行缓冲，单整数主键用既有整数身份查重，编码和诊断保持原样。三个 Rust 套件共 30 项通过（含无符号 BIGINT 边界、重复键失败后保留先前写入、列映射与提交可见性）。冻结原生库在同一 1 秒断言下通过八次延迟 FIN（288–947 毫秒）、七种断连和五包 Go race；`vet`、版本检查及重建字节比较也通过（`disconnect-compact-wire.exit=0`）。固定 MO 原版 `dml/insert/insert_duplicate.sql` 的 427/143 和 `on_duplicate_key.sql` 的 130/9/8 忽略与范围冻结一致，成功、差异和首差文件逐字未变，无异常、超时或基础设施诊断（`disconnect-compact-official.exit=0`）。同候选大批写集仍需物化，门槛的长尾继续由集成门禁守护。

紧凑缓冲候选 `target/mo-regression/disconnect-compact-buffer.rmLca6PQ/mors`，SHA-256 `11adf666aed47f95b42e10ca414eec8cc0d283c9d252eb63f24f3d2f62fba57c`。普通行存 `INSERT SELECT` 在单整数主键且无二级索引、外键和自增的条件下，保存分块编码和整数键，复用行写入和派生列块维护。输入查询仍可物化，写入前仍完成赋值和重复键检查。冻结原生库 SHA-256 `8daab9a672348a5228ac8be5604c04138691f597d6084d50a8a9a1742d38f3c2`；原断连测试加 Go 竞态检测执行 5 轮 × 7 种模式，全部通过。延迟 FIN 五轮断开后 DDL 加 INSERT 分别耗时 56.217、39.526、12.894、26.344、17.846 毫秒（`disconnect.exit=0`）。保留原 SQL、1 秒门槛和断开后回滚断言；测量范围为本机该冻结件与指定负载。

首次完整门禁的 Rust 测试 `w4_p1f2_legacy_candidates_residual_and_switch` 在子进程建表时返回 1050/42S01。旧测试使用进程号作为临时库路径且从未清理；复用路径注入旧库可确定性复现（`join-fixture-before.exit=101`）。测试现在先独占创建独立目录，在会话及引擎释放后回收。原失败测试与同样的旧库注入均通过（`join-fixture-focused.exit=0`、`join-fixture-after.exit=0`）；注入库逐字节保持，新建目录已清理。SQL 实现和 JOIN 断言保持原样。

同一冻结候选的完整 `make check` 退出 0：Python 108 项，Rust 183 组、1,997 项通过、60 项忽略，Go 五包竞态检查、`vet` 和版本检查通过（`check-fixture-isolated.exit=0`）。重建的 `bin/mors` 与冻结件逐字节相同；二进制和原生库的 SHA-256 均匹配。

固定 MO 的 `insert_duplicate.sql` 为 427 匹配、143 差异，`on_duplicate_key.sql` 为 130 匹配、9 差异、8 忽略。使用与上一个冻结候选相同的测试器字节码、补丁、Java 版本、原始 SQL 和预期结果；成功、差异和首差报告逐字节一致，无超时、异常、漏执行或基础设施诊断。两次回放均因既存差异退出 1，逐条比较退出 0（`replay-compare.exit`；报告目录 `disconnect-compact-buffer-rmLca6PQ-matched-*`）。

原生接口版本实测：把暂存的新 Go 网关与真实 ABI 15.0 静态库交叉链接，`mors version` 退出 1，明确要求 15.1；常规冻结制品返回 ABI 15.1（`final-abi-mixed.exit=0`）。固定官方测试器的严格列宽和内置库清理自检均通过（`final-tester-selfchecks.exit=0`）。

最终候选的 `make restore-wire-crash` 通过表、库、账号与集群四种范围的 16 项 SQL 服务进程强杀测试（`final-restore-wire-crash.exit=0`）。普通构建恢复后，二进制与原生库再次匹配冻结摘要（`final-restore-ordinary-build.exit=0`）。

### MySQL 文本多语句参考契约

`reference-probe/text-multi-fixture.OTu5Q4Jb` 使用 MySQL C 客户端 9.7.1，对比固定 MO 与断连冻结候选。MO 广告 `CLIENT_MULTI_STATEMENTS`；请求位为 0 或 1 的客户端均能读取两份结果，`COM_SET_OPTION` 选项 0、1 之后均保持该行为。字符串和块注释内的分号保留；只有中间结果带 `SERVER_MORE_RESULTS_EXISTS`。这一结果与 `mysql_cmd_executor.go` 的文本查询分支整包解析并循环逐句执行一致，该分支不读取多语句选项位。

合成临时表验证：后句语法非法时首句 INSERT 没有执行，读回 0 行；后句运行失败时可读取首句受影响行数，读回仅有 20，随后 INSERT 没有执行；同一请求的 `BEGIN; INSERT; ROLLBACK; SELECT` 正确切换事务状态且读回 0 行。带合法多语句的二进制 PREPARE 在 MO 返回 20105/HY000。冻结 mors 在两种握手下对有效文本批次和预处理批次都返回 1235/0A000；语法错误的 1064/HY000 及无前序写入保持。

固定 MO 的 `mo.tsv` SHA-256 `a41089d30870859910c6b84d8c6907395a9bfa3fcb0fb23908c0f45843180554`，mors 的 `mors-red.tsv` SHA-256 `e60c3f34ed31acfce1c707a10fefa70ccc776039e486137be8b48491a1e0aa26`。首轮探针对不存在的表预期 1146，实际运行诊断为 1064；原退出值保留，独立复核 `mo-assertions.exit=0`，按线上结果保留诊断差异。当前记录为参考契约及修前证据。

### 无显式主键 DELETE 的独立对照

`reference-probe/hidden-delete-isolated.eZrSAiiL` 用真实 MySQL 三连接复现原版第 503 行的锁等待：固定 MO 在字符谓词命中一行的锁定读期间，允许对不相交整数值的显式事务及自提交 DELETE，两个相同值的行都删除；显式事务内可读到删除结果，第三连接仍见原行，回滚后恢复两行。带唯一索引表上的不相交自提交 DELETE 同样先于放锁完成。冻结 `d426e9f4…` 的三项 DELETE 均等到放锁；字符 `IN` 命中同行的 DELETE 在两端均等待。`mo.tsv`、`mors.tsv` SHA-256 为 `c7dfd416eb5a8346ead68269aa6dc7c7dd591fa20be8d898d4eda63e41ae6310`、`eb4fd59e8cfde59c3cd6e29093375a33f46d7ee7de2f2be8f8535abf30f761e2`。该对照轮尚未更改无主键 DELETE 事务路由。

两条 Rust 修前反例分别在普通索引和唯一索引表的不相交自提交 DELETE 上返回 1205（`hidden-delete-v2-red.exit=101`）。冻结 `mors-alignment-hidden-delete-v2`（SHA-256 `2603a33d8eb90ab6402543889159cdf00997d4413bdbb1b85403431d90f19142`）复用隐藏行键、普通唯一键和原生写视图重验，58 项定向测试通过。真实三连接验证未命中行的删除、重复行全部删除、同行等待及唯一键重插；重开后仍读到预期三行。`reference-probe/hidden-delete-v2-final.hApN61wm/{mors,reopen}.tsv` SHA-256 分别为 `af89d2fefac98b6e5ab6f7de6933a20512e42369ca171fa4789484a30f4b9413`、`ecf19f5329af1df56f4d05ed26187060e03138e02c41446a24f00320c904a497`。显式事务的无主键 DELETE 继续沿用原路由。

原版 `select_for_update.sql`（`alignment-9UgX0W3f-hidden-delete-v2-select_for_update`）共 643 条，560 匹配、39 差异、38 忽略、6 异常。第 503 行及第 504、507 行读回新增匹配，既有成功全部保留。首个 JDBC 超时移至第 698 行；其余超时在第 722、906、920、969、994 行。`fake_pk/fake.sql` 和 `unique_secondary_index.sql` 的成功、差异及首差报告与上版逐字节一致。三份报告均无整文件超时、基础设施或解析错误、未执行和未报告；同版官方输入及严格元数据比较保持一致。锁文件摘要 SHA-256 `0bacbdbd520a40e6372e6c1f742a584279e32c254c956677657aee0c737f559f`。

同一冻结候选的完整 `make check` 退出 0：Python 108 项，Rust 183 组、1,981 通过、60 忽略，Go 五包竞态检查、`vet` 和版本检查通过，包含原 1 秒断言的断连回归。`cmp bin/mors` 与 `mors-alignment-hidden-delete-v2` 字节一致；`hidden-delete-v2-{directed,official,wire,check,validation}.exit` 均为 0。本次累积门禁覆盖前序范围锁和断连修复，前序单独候选的失败记录保留。

### 后续预处理删除、算术谓词和子查询锁的对照

`reference-probe/lock-later-shapes.WAyJwrt2` 在固定 MO 与冻结 `d8e6afaa…` 上隔离第 698、722、906 行。固定 MO 在主键范围被锁时允许不命中的 `DELETE WHERE k IN (?)`，直接字面量版也一样；候选均等待，确认差异在 DELETE 的行锁范围。固定 MO 对 `id+2>=5` 锁住命中的主键，非命中点写可继续；候选也阻塞非命中点写。含相关 `EXISTS` 的锁定读中，固定 MO 允许更新实际读取的子查询表行，命中的外表行仍等待；候选两者都等锁。两端的最终读回均符合各探针预期。`mo.tsv`、`mors.tsv` SHA-256 为 `6b6a4a99d55ba5335b929d9afc9d7119f8ec139753d4f0703ec2f64fcb95175e`、`54da114daaddc9f3c785bcdc6e35e61ffa6ac4ba50b9943218bb7726614e9659`。

`reference-probe/lock-subquery-scope.RmSiGlKk` 进一步隔离第 906、920 行，固定 MO 在相关 `EXISTS` 和独立 `IN` 两种锁定读中均允许更新参考表实际读取的行、未命中外表行和外表 NULL 行；两个命中行的冲突对照均等待放锁。冻结 `2603a33d…` 的八种更新均等待；放锁后读回一致。`pkg/sql/plan/query_builder.go:3355–3376,5771–5816` 将锁算子放在 WHERE 后，并在 SEMI、ANTI、SINGLE、MARK 节点仅追踪左侧锁目标。`mo.tsv`、`mors.tsv` SHA-256 分别为 `a75ed28e9781df4c39ce90b9e7c6c6ea539dd4876fafac26153882b85620c287`、`bd1568894faeb965a252e699567ce87709ab0566295a14cd8ecbfcf9dcabee46`。

`reference-probe/lock-cte-view-scope.oE8uggIL` 隔离第 969、994 行，并检查派生表及基表 JOIN 派生表。四种查询均返回主键 1、2；固定 MO 允许更新未返回的主键 4，返回的主键 1 在 CTE、视图、派生表和普通 JOIN 两侧均等待。冻结 `2603a33d…` 的 10 项更新均等待。等待释放后按三连接核对更新结果。`mo.tsv`、`mors.tsv` SHA-256 分别为 `51c4ffd1e3c781583e7e51aa5ad408a25ecae84512acc32699ee3cacba988801`、`7937e9fa44bcafe99f65b5cc1e41abb3b44ecdb2e7c3d53e62da798aa3c5b5af`。实现仍需让锁计划拿到经过 LIMIT、JOIN 的基表键，并保留各视图的权限语义。

`reference-probe/lock-cte-view-boundary.png9z6zd/mo.tsv`（SHA-256 `f8e96d15fcb6ea879d6f14bab0b5ef4ef802713a27052f1467c8466b2cdd1c01`）进一步区分了内外层算子。派生表和视图的外层 WHERE、视图省略主键的投影、JOIN 后过滤均只锁实际参与的基表行 1，其他连接可更新行 2、4。顶层 `ORDER BY … LIMIT 1 FOR UPDATE` 锁住排序截断前的三条基行。冻结 `e4c172f7…` 的同一探针 15 项均等待；其中 8 项比固定 MO 多等锁（`reference-probe/lock-cte-view-mors.pgAGzMeP/mors.tsv`，SHA-256 `c9d7de9f0d389d22c2a80f69b964141f37b2803acf8cbf90d2d0e8796c8c4264`）。`reference-probe/recursive-cte-lock-reference.m9R9dC5K/mo.tsv`（SHA-256 `aac847109deb8ff87c6114eba813059c10dd96e72014028e07e7f8f7511306a6`）区分实际引用递归 CTE 的 20105/HY000、无锁递归读、未引用递归声明及带 RECURSIVE 关键词的非递归声明。后三种固定 MO 可执行。

### LIMIT 视图、派生表和 CTE 的锁定读

锁定读在内核保留基表的真实存储键，经过内层排序、OFFSET、LIMIT、外层过滤和普通 JOIN 后再收集参与行。投影可以省略主键；同值行保留各自身份；LEFT JOIN 补出的 NULL 一侧没有行锁。等待后以刷新后的读已提交视图校验物理表和键集，排名变化时只撤回本语句新锁并重试。每次捕获最多扫描 65,536 个物理键、收集 1,024 个不同键；超限和不支持的形状继续沿用原锁分类，普通 SELECT 直接 JOIN 持久视图仍受既有执行限制。

固定 MO 新探针 `reference-probe/limit-lock-top.Rjf58qCE/mo.tsv`（SHA-256 `e054e3a64ee44b58f214818f169e196e663e7f8f115c4e71cd5510a322718b7e`）验证正数顶层 LIMIT 只裁剪返回行，顶层 LIMIT 0 时视图和派生表均不取得行锁。修前候选在 LIMIT 0 的行更新返回 1205（`limit-lock-zero-red.exit=101`）。最终定向 Rust 测试共 64 项通过（`row_locking` 55、`derived_tables` 6、`view_cte_binding` 3），覆盖等待后排名变化、同值行和省略主键、OFFSET、外连接空侧、定义者与调用者权限及顶层 LIMIT 1/0。

冻结 `mors-alignment-limit-lock`，SHA-256 `26102319db900c3862672fe1a387707ef46ebcc8bde3baef98f34a92abb282fb`。随机回环端口真实 MySQL 客户端共 34 项，与固定 MO 的三份 TSV 逐字节一致（`reference-probe/limit-lock-final.3AmooEyp/`，`run.exit=0`）：10 项 CTE／视图／派生表及 JOIN 两侧的命中与排除，15 项外层过滤／省略主键／JOIN 后过滤／顶层正数 LIMIT，9 项视图和派生查询的顶层 LIMIT 1/0。

固定原版三份回放（匹配／差异／忽略／异常）：

| 原文件 | 修前 → 修后 | 结论 |
| --- | --- | --- |
| `pessimistic_transaction/select_for_update.sql` | 575/28/38/2 → 579/26/38/0 | 第 969、994 行并发更新及第 972、997 行读回新增匹配，原匹配全部保留；其余 26 条差异均为第 542 行 KEY 分区建表及后续断言，差异正文逐条相同。 |
| `fake_pk/fake.sql` | 11/10/0/0 → 11/10/0/0 | 成功、差异和首差报告逐字节一致。 |
| `pessimistic_transaction/unique_secondary_index.sql` | 411/14/9/0 → 411/14/9/0 | 成功、差异和首差报告逐字节一致。 |

三份 tester 都因既有差异退出 1；逐条审计退出 0。无整文件超时、基础设施错误、解析诊断、未执行或未报告。`limit-lock-official-audit.json` SHA-256 `ae0a402618255de6ca81448a063af9455d4560ef4966c3983cbcd69acd2459f0`。

同一冻结候选的 `make check` 退出 0：Python 108 项、格式、严格 Clippy、restore feature 编译、Rust 1,993 通过／0 失败／60 忽略（主测试结果，另有 3 个恢复子进程报告）、Go 五包竞态检查、`vet` 和版本检查全部通过。`make inventory` 覆盖 644 个代码文件。门禁重建产物与冻结二进制逐字节一致，`limit-lock-v2-check.exit=0`。

### 递归 CTE 锁定读诊断

固定 MO `f964de9b…` 的 `pkg/sql/plan/query_builder.go:2647–2665,4597–4660` 在递归成员直接引用 CTE、且顶层 `SELECT ... FOR UPDATE` 时返回 `20105/HY000 not supported: SELECT ... FOR UPDATE on a recursive CTE`；固定 MO 的普通递归读、未引用递归声明和仅带 `RECURSIVE` 关键词的非递归声明仍可执行。候选在 `sql.rs::lower_nonrecursive_with` 增加了同一诊断，当前只接受一个 CTE、`UNION ALL`、无递归锚点引用、递归成员一次直接表引用、内连接或交叉连接的形状；外连接、派生表和多 CTE 仍沿通用递归 CTE 未实现路径。10+6+6+3 项相关 Rust 测试通过，`make inventory`、`git diff --check`、普通构建及真实 MySQL 探针通过。冻结候选 `mors-alignment-recursive-cte-lock` SHA-256 `302b91bdcff2381ebe7c581f0e9754e3a5751fc5c356681cc2aa1bbc33cca269`。原版 `pessimistic_transaction/select_for_update.sql` 由 574/29/38/2 变为 575/28/38/2，既有成功项全部保留，新增第 984 行递归 CTE 成功匹配；两条 JDBC 超时仍在第 969、994 行；无整文件超时、基础设施或解析诊断、未执行及未报告。`alignment-9UgX0W3f-recursive-cte-lock-select_for_update/summary.json` SHA-256 `f1f7ee6659da650713d26542ae4b126b88b61dea5c6ef031dc2003e9ca261636`。候选 `reference-probe/recursive-cte-lock-green.oLPsPofm/mors.tsv` SHA-256 `81321dbf5852a02a18a4274098ba4a262f60da151a5923934a914b49ac3070fc`，与固定 MO 探针第一行逐字相同。

同一冻结候选 `recursive-cte-lock-check.exit=0`：108 项 Python、格式、严格 Clippy、restore feature 编译、183 组 Rust（1,989 通过、60 忽略、零失败）、五个 Go 包竞态检查、`vet` 和版本检查通过。`cmp bin/mors` 与冻结二进制逐字节一致，二进制前后摘要一致；Go 构建标识与原生静态库和头文件组合摘要 `e694d68d4a643e904dacfa9262a989939ce0ecd7a49f5baeac439e5fa9c0b09c` 一致。本轮网关断连回归通过，前一冻结版本的延迟 FIN 长尾失败证据仍保留。

### 有界纯主键比较合取

固定 MO `f964de9b…` 的 `pkg/sql/plan/query_builder.go::collectLockTargets` 与 `pkg/sql/colexec/lockop/lock_op.go` 对过滤后的行键加锁。双连接探针 `reference-probe/primary-conjunction-reference.6ABmLCOw` 确认：严格边界行可更新、空结果区间可插入、部分命中区间的间隙可插入；实际命中行更新仍等待。空结果下独立 `DROP INDEX … ON` 可完成，`ALTER TABLE … ADD COLUMN` 和 `TRUNCATE TABLE` 等待。修前候选七项均等待；Rust 修前用例在边界行更新返回 1205（`primary-conjunction-red.exit=101`）。参考与修前 TSV 的 SHA-256 分别为 `259b508f454eb7f34022477ca721f014632a23b6355ebb4d4bbf53cd27154b22` 和 `3eb993424b7c4bca0a7853812e6f8710bfd9a0247e12f65f6114d18421cdd949`。

冻结 `mors-alignment-primary-conjunction` 的 SHA-256 为 `aaf5dfa7bd2e34907047a16cee5df3eae76aedf93703fa7dd23d19af6a697f80`。有界暂存列存锁定读对已分类为非单点范围的纯整数主键比较合取复用命中行扫描、意向锁和锁后重验。49 项行锁及 6 项锁定读 Rust 测试、`make inventory` 与差异检查通过。真实 MySQL 双连接结果 `reference-probe/primary-conjunction-green.xd4YQt9E/mors.tsv`（SHA-256 `889fa3ebc91c5de8a490b0e1801d3de3e306011da080936a3b6aafe54cbebc88`）七项中六项与固定 MO 一致，独立 `DROP INDEX … ON` 仍等待。单点和矛盾区间、行存、历史表、顶层 LIMIT 以及超预算回退保留原路径。

固定原版三份回放的成功与差异报告逐字节一致，既有匹配全部保留。各 tester 因剩余差异退出 1，双连接及逐条审计 `primary-conjunction-oracles.exit=0`。无整文件超时、基础设施错误、解析诊断、未执行或未报告；锁定读第 969、994 行仍为 JDBC 超时。

| 原版文件 | 总数 / 匹配 / 差异 / 忽略 / 异常 | 回放标签后缀与摘要 SHA-256 |
| --- | --- | --- |
| `pessimistic_transaction/select_for_update.sql` | 643 / 575 / 28 / 38 / 2 | `select_for_update` · `0ca3e874fbf6dbdb4276ba68ff435b3c71382c17e5f49eb57a85916efc2cd397` |
| `fake_pk/fake.sql` | 21 / 11 / 10 / 0 / 0 | `fake` · `e6afdedd663de76f5832885f18948d12c3b7c153af4ef187082b0252060f67c1` |
| `pessimistic_transaction/unique_secondary_index.sql` | 434 / 411 / 14 / 9 / 0 | `unique_secondary_index` · `6aafe7fe7c085eb1ebad88b9c00208b09b54071d4a1d2f24cc46db0d5e4a8b1e` |

完整标签前缀为 `alignment-9UgX0W3f-primary-conjunction-`。

同一冻结候选 `primary-conjunction-make-check.exit=0`、`primary-conjunction-check.exit=0`：Python 108 项、格式、严格 Clippy、恢复特性编译、Rust 183 组（1,990 通过／零失败／60 忽略）、Go 五包竞态检查、`vet` 与版本检查通过。重建前后 `cmp bin/mors` 与冻结件逐字节一致，Go 构建标识与原生静态库及头文件组合摘要 `a14480288d227dc6a0bb578205a5694bf750ea4c3a12e8964c912ec941a8ca7c` 一致。网关断连回归本轮通过；历史延迟 FIN 的长尾仍单列跟踪。

同一冻结件的全套 `alignment-9UgX0W3f-primary-conjunction-suite` 覆盖 72 个领域的编排与 1,009 份官方输入清单。tester 退出 1；实际比较 **60,157** 条，**42,917 匹配、17,240 差异**，另有 1,078 忽略和 29,457 异常。文件为 192 通过、511 失败、7 上游忽略、228 异常、71 未执行；304 份没有有效比较。`dml` 和 `optimizer` 仍达到 90 秒领域预算，分别有 49 和 21 份未执行；另有 `function/udf.sql` 未执行。`pessimistic_transaction` 与上次全套计数一致：第 31 行首次取连接失败，出现在 `snapshot/restore_skip_experimental_index_flag_check.sql` 的显式 `sys:dump` 会话被拒后。39 份文件出现取连接失败日志，合计 4,208 条异常；同冻结锁定读的单文件结果独立保留。首个异常原文件同 SHA 隔离对照：`alignment-9UgX0W3f-primary-conjunction-snapshot-default` 用默认夹具复现 13 匹配、70 异常；`alignment-9UgX0W3f-primary-conjunction-snapshot-approved-fixture` 按原例系统会话配置临时实例，完成 71 匹配、12 差异、零异常。首差为第 93 行 `SET experimental_hnsw_index=1` 未实现。两轮均因剩余问题退出 1，无整文件超时或文件级基础设施错误。两份摘要 SHA-256 分别为 `806bd4876214abb27fa7fd4449e2db05446b419126bcd430f3fe92a43f13f9da`、`ea73f371b8a971398c60cbd7f27706d9ffeccd87e98332496c470b7822f0b8a5`；单文件不同配置的结果不回填全套。

与上一全套 `alignment-9UgX0W3f-staged-primary-suite` 对照确认候选摘要、相同输入清单和已报告领域的比较口径，18 份文件计数或状态有变化。四份由异常变为有比较差异；唯一由失败变为通过的 `operator/in_range_operator.sql` 为 368/368，上一冻结件也曾在隔离复跑达到该结果。全套变化不归因于主键合取修复。`primary-conjunction-suite-resumed.exit=0` 为证据审计退出码；套件摘要 SHA-256 `6c6ff56b5b33cd582f8bd08f0a0f851fb49198864525a15efa0154130b36215c`，`primary-conjunction-suite-file-diff.json` SHA-256 `c20ce9f55b60a9327c5e0c98f5d6af4db60e0b3af7ffcf34b322d9643b1436ef`。

### 有界整数 IN 删除与算术谓词锁定读

两条 Rust 修前反例分别在预处理 `DELETE WHERE k IN (?)` 和算术谓词锁定读期间的不相交 UPDATE 上返回 1205。冻结 `mors-alignment-prepared-arithmetic`（SHA-256 `bd7def7b3f58c75e2dd3d2ab05ff7747fba339c4a319f9f7ed44f0769aec345f`）复用有界结果行锁和锁后重验：自提交 DELETE 在参数绑定后按命中主键及旧普通唯一键加锁；确定性整数算术比较沿用正常求值器。70 项定向 Rust 测试通过。`reference-probe/prepared-arithmetic-final.n4TozGdL` 的真实三连接验证两种形状的不相交写入、命中等待、索引读回和重开；该轮仍保留修前的 EXISTS 参考表等待。`mors.tsv`、`reopen.tsv` SHA-256 分别为 `30697260225ab67f040f7e98d9db75882b05ce957b558f1f38975ea16db7689c`、`6550f59cab52e71e229b3f1c99487ac79167cb401e05fa164699437dde6199dc`。

原版 `select_for_update.sql`（`alignment-9UgX0W3f-prepared-arithmetic-select_for_update`）完成 643 条：565 匹配、36 差异、38 忽略、4 异常。第 698、722 行和三个相邻断言新增匹配，既有成功全部保留。尚存 JDBC 超时为第 906、920、969、994 行。36 条比较差异包括分区建表及连锁 26 条、子查询超时连锁 7 条、CTE 和视图超时连锁 2 条、递归 CTE 拒绝诊断 1 条；语义首差仍为第 542 行分区建表。`fake_pk/fake.sql` 与 `unique_secondary_index.sql` 的成功、差异和首差报告与上一冻结候选逐字节一致；三份均无整文件超时、基础设施或解析错误、未执行及未报告。锁文件摘要 SHA-256 `20e3cce3ac1867d8cd8b58d4bcfaa354a2d3acff81d14cf8ff9431d76ca0fe7a`。

同一冻结候选的 `make check` 退出 0：Python 108 项，Rust 183 组、1,983 通过、60 忽略、零失败，Go 五包竞态检查、`vet` 和版本检查通过。`cmp bin/mors` 与冻结二进制逐字节一致；Go 链接构建 ID `402900c4924a04def29a4d572e8bc0f8e2abf73650650138433168800c8ad511` 与 Rust 静态库和 `api/native/mors.h` 的组合摘要一致。`prepared-arithmetic-{directed,wire,official,check,validation}.exit` 均为 0。

### 有界子查询谓词锁定读

修前精确测试的引用表更新返回 1205（`subquery-lock-red.exit=101`）。冻结 `mors-alignment-subquery-lock`（SHA-256 `907148b6673191faa12fca66d4f27fe6407859fa6b6401deb03b8d9957df2541`）对单整数主键列存表的有界正向 `EXISTS` / `IN` 复用正常子查询求值与外表行锁重验。64 项定向 Rust 测试通过，覆盖等待后新增和移出匹配集、事务私有行、授权拒绝和授权后成功、NULL、257 行时回退排他。三连接探针 `reference-probe/subquery-lock-final.oI0DlM7n/mors.tsv` 与固定 MO 8 项逐字节一致：引用表、外表未命中及外表 NULL 行更新先于放锁，外表命中行等待。`mors.tsv`、`reopen.tsv` SHA-256 分别为 `a75ed28e9781df4c39ce90b9e7c6c6ea539dd4876fafac26153882b85620c287`、`c79ccc86fb944c4430fef1a75f03b5c6106d18cfa49703093e82e6fc7bf0bb64`；重开读回外表四行、内表两行。

原版 `select_for_update.sql`（`alignment-9UgX0W3f-subquery-lock-select_for_update`）完成 643 条：574 匹配、29 差异、38 忽略、2 异常。新增 9 条匹配，含第 906/920 行内表更新、第 908/922 行外表更新及后续读回，旧成功全部保留。余下 JDBC 超时位于第 969、994 行；29 条差异含分区相关 26 条、CTE/视图超时连锁 2 条、递归 CTE 诊断 1 条。两个守护文件的成功、差异及首差报告逐字节相同。三个 tester 进程因剩余差异退出 1，外层逐条对照退出 0；三份报告均无整文件超时、基础设施或解析诊断、未执行及未报告。锁文件摘要 SHA-256 `35917f287fab9109abcdd85a670999262cbf831c32d3ad074ac3db32bccae1d8`。

同一冻结候选的完整 `make check` 退出 0：Python 108 项，Rust 183 组、1,987 通过、60 忽略、零失败，Go 五包竞态检查、`vet` 和版本检查通过。`make inventory` 覆盖 642 个代码文件。`cmp bin/mors` 与冻结二进制逐字节一致；`subquery-lock-{directed,wire,official,check,validation}.exit` 均为 0。

### 无显式主键列存表的暂存 DELETE

新回归在修前的无冲突显式 DELETE 上返回 1205（`hidden-staged-delete-red.exit=101`）。冻结 `mors-alignment-hidden-staged-delete`（SHA-256 `e4c172f7580894372c17ca1be67529f5c8d866f95e2429f64dae71ee2509fb19`）复用已存隐藏行键、过滤锁重验和列存暂存回放。83 项定向 Rust 测试通过，覆盖同值重复行、保存点回滚、索引私有读、另一会话的隔离、唯一键等待及提交后重用。`reference-probe/hidden-staged-delete-final.NZlIRWUS` 中真实三连接的 `mors.tsv`、`staged.tsv` 与固定 MO 探针逐字一致；无索引和普通索引两种表上，非冲突 DELETE 可在放锁前回滚或提交。另用三连接验证 `ROLLBACK TO SAVEPOINT` 恢复本事务的二级索引视图，后续 DELETE 可提交，唯一键可重用（`reference-probe/hidden-staged-savepoint.iu5Llu1H/mors.tsv`，SHA-256 `dbfbe0c118c76e834a5731443f1ca9de31f8a1af5f597159b226470b7f933a71`）。

同一冻结版本正常重开后，索引点查与表扫描一致；提交前强杀后，原行和旧二级索引可见；收到 COMMIT 成功后强杀，原行及旧索引条目均已删除，唯一键可重新插入。`reopen.tsv`、`crash-private.tsv`、`crash-committed.tsv` SHA-256 分别为 `568ab0e03decc60a00ec177a5fcf59f244aadd7cd5a589cd6035b607de457cb3`、`1309eae3eb539ab4792aefba685207b808c3406400d42626bee5ebce9ee00f6e`、`dfdc51b9c6cd9e2b0cf1bd63f35fbc1eae57d5aa800effe5f9c16ef5d6941a6a`。这是本机进程强杀证据，断电恢复另验。

原版 `select_for_update.sql` 保持 643 条：574 匹配、29 差异、38 忽略、2 异常；三份官方回放的既有成功全部保留。`fake_pk/fake.sql`、`unique_secondary_index.sql` 的成功、差异和首差逐字节相同。三份报告均无整文件超时、基础设施或解析诊断、未执行及未报告；tester 仍因差异退出 1，比较审计退出 0。锁文件摘要 SHA-256 `905a7249aadef38a7f550e948c422434b42608d722af6b9ef4a55d1dbc60ea39`。

`hidden-staged-delete-check.exit=1`：108 项 Python、格式、严格 Clippy、restore feature 编译、183 组 Rust（1,988 通过、60 忽略、零失败）和四个 Go 包的竞态检查通过；网关唯一失败为 `TestDisconnectedWriterReleasesTransaction/active-delayed-fin` 超过原定一秒。该轮未运行后续 `vet` 和版本步骤。重建 `bin/mors` 与冻结候选逐字节相同，二者构建标识均为原生静态库和 ABI 头文件的摘要 `1eeb5856b496c9e18d05a662bdd3742ff18070b9cc3909c1dfa920e1df18db7c`。同静态库的五轮定向复跑四次通过（477、505、892、892 毫秒），一次超过一秒并返回 1205。后续采样 `disconnect-hidden-staged-profile.SYMCWyib` 的三轮均通过（361、742、916 毫秒），重现取消后的写集及输入行释放栈；这三轮未复现超时。显式 DELETE 专项通过，原冻结候选完整门禁未通过，保留断连长尾问题。

### KEY 分区表的持久目录与回滚边界

原版锁定读第 542 行是语义比较的首差；`PARTITION BY KEY(c1) PARTITIONS 4` 在冻结 `2603a33d…` 上被解析器拒绝。`reference-probe/partition-key-scope.Iuj42XDM` 的固定 MO 接受建表并在 `SHOW CREATE TABLE` 显示 `algorithm = 2`，`information_schema.partitions` 显示 `p0`–`p3`。隔离客户端验证插入、普通字段更新、删除后回滚，重开行数据和分区目录逐字一致。`SELECT ... PARTITION(p0)` 在固定 MO 返回 1064；改变分区主键的 UPDATE 在两次独立试次均报 `ExpectedEOB`，重开仍保留旧键。首次失败证据保留于 `partition-key-scope.TH3mfjpN`。第二轮 `mo.tsv`、`mors.tsv`、`mo-reopen.tsv` SHA-256 分别为 `36a770a2b3bb597d24669ecd4188bc13a29083efb93f6855e3d391c38b0fd750`、`70ff2bc812ca0bf8b9fff7ebe25780f34df5b549c32e967c1ad1fecff7445c01`、`920751512405eecc350538fccee143661de1d3d1a1b8053f845736cef18ef217`。

固定 MO `pkg/sql/plan/build_ddl.go:798–805,991–1016` 保存分区定义和 feature，`pkg/sql/compile/ddl.go:1808–1816` 将建表交给分区服务。兼容实现需要持久化逻辑表和分区定义，保证重开与历史读取后仍能绑定，并独立验证分区路由、索引和 DDL 原子性。等待持久目录及格式方案确认，仅继续只读取证和无关切片。

## 列存 FLUSH 按名解析

冻结候选 `df8a727d60598e176b288584b3b74cced9ad0d81f2046d4a031acb9b3ca0efa3` 的 `make inventory`、`git diff --check`、`make check` 均通过。`reference-probe/flush-column-final/` 的真实 MySQL 客户端确认系统管理员按库表名、带账号后缀的名称和数字 ID 均成功，普通租户拒绝保持。事务内 FLUSH 之后仍读到本事务写入，回滚后只留下已提交行。Rust 定向 `control_barriers` 覆盖准备阶段、其他会话隔离和进程强杀后的重开。

| 未改官方文件 | 修前 → 修后（匹配／差异） | FLUSH 行结论 |
| --- | --- | --- |
| `pessimistic_transaction/flush.test` | 31/4 → 35/0 | 4 条严格通过 |
| `git4data/branch/diff/diff_7.sql` | 23/10 → 29/4 | 6 条严格通过 |
| `git4data/clone/clone_appendable_obj.sql` | 18/5 → 19/4 | 1 条严格通过 |
| `git4data/branch/diff/diff_10.sql` | 44/31 → 44/31 | 4 条得到正确 JSON、列精度仍差；4 条因上游 DATA BRANCH 未建成目标表而明确报缺表 |
| `vector/vector_ivfflat_null_entry_panic_minimal.sql` | 9/10 → 9/10 | 1 条得到正确 JSON、列精度仍差 |

五份报告均无异常、超时或基础设施错误。20 条 FLUSH 语句的对照见 `column-flush-file-audit.json`（SHA-256 `b6a324635e79997221b8364da739ed28b6779717f1fe76d5f942ecd1b67959af`）。本次确认列存名称解析与本地提交屏障；wire 列定义、DATA BRANCH 前置路径、物理封块和跨节点控制分别保留。

## `COM_SET_OPTION` 命令

冻结 mors SHA-256 `86ad0e95677d48e645c318ed553172fa469812ef07769227ce232335cdb5415a`。独立回环服务和临时数据目录，固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，双方使用 MySQL C 9.7.1。原始输出及探针见 `target/mo-regression/alignment-9UgX0W3f/reference-probe/set-option-candidate.tBQ9zc3S/`。

- 两种握手请求各发送六帧：选项 0、1、2、参数过短、无参数、带尾随字节。双方共 12 种组合均收到序号 1 的 OK，随后 PING 成功。修前候选的同一探针 12 次都返回 1235/0A000。MO 声明 `CLIENT_MULTI_STATEMENTS`，mors 握手仍保留原能力表；OK 包分别为 `0000001208000000` 和 `0000000200000000`，差异为 MO 的诊断状态位。
- `mysql_set_server_option` 的 6 次调用均成功，调用后 PING 和 `SELECT 17` 成功；各连接最后仍能读取 `SELECT 19`。同一连接发文本多语句时 MO 返回两组结果，mors 继续返回 1235/0A000。二进制预处理在两端均拒绝多语句，MO 为 20105/HY000，mors 为 1235/0A000。`deltas.json` SHA-256 `8ce5d7a40e44394e0d730e2e24feddfa06454785bde4cf462485c74a01989d35`。
- Go 协议回归 14 种组合覆盖两种初始标志、事务状态、连接其他标志和回包序号；修前失败，修后通过。固定官方用例库无直接调用该 wire 命令的 SQL 文件。邻近原文件 `prepare/prepare_transaction.sql` 修前与修后均为 95 匹配、6 差异、0 忽略、0 异常，两轮退出 1，成功和错误逐条记录字节一致。首差在第 64 行执行显式事务内的预处理建表。证据标签 `alignment-9UgX0W3f-set-option-prepare-{before,after}`，均使用同一原始用例、测试器和 `REPEATABLE-READ`。

`make inventory` 覆盖 645 个代码文件。`set-option-check.log` 的 `make check` 退出 2：Python 108 项、格式、严格 Clippy、restore feature 编译、Rust 1,993 通过／0 失败／60 忽略（主测试结果）、普通构建均通过。唯一失败是 `TestDisconnectedWriterReleasesTransaction/active-delayed-fin` 超过原 1 秒断连释放门槛并返回 1205；该测试不发送 `COM_SET_OPTION`。重建产品与冻结件字节一致。停止 Rust 测试负载后，使用同一原生库执行 Go 五包 race（包含原断连测试）、`vet` 和版本检查全部通过，`set-option-go-tail-recheck.exit=0`。保留聚合门禁的首次失败，断连长尾继续单独跟踪。

## 完整门禁来源

`lock-prefix-like-check.log` 在默认 Rust 测试线程栈、`RUST_TEST_THREADS=4`、`GOMAXPROCS=2` 和 `GOFLAGS='-p=1 -parallel=1'` 下通过完整 `make check`：108 项 Python 测试，Rust 183 组 1,974 通过、0 失败、60 忽略，Go 五包 race、vet 和产品版本检查通过。七种断连模式在已有 1 秒断言下通过；此前并行配置下的延迟 FIN 失败仍保留。退出 0，`cmp bin/mors` 与 `mors-alignment-lock-prefix-like` 字节一致。此前隐藏行 UPDATE、普通 INSERT 及前缀 LIKE 的累积实现进入同候选门禁；该结果归属于本次冻结 SHA。

`cancel-publication-check.log` 的 `make check` 执行到 Go race、vet 和产品版本均成功；外层任务退出 1。该轮 Rust 与产物阶段之间工作树加入了有序 DELETE，最终 `bin/mors` 的 SHA-256 为有序候选 `24fd819c…`，末尾对取消冻结候选的字节比较失败。该轮不计作任一冻结候选的完整门禁。

独立 `ordered-delete-check.log` 的 Python、格式、Clippy 和恢复特性检查通过；`make check` 退出 2。Rust 内核单元阶段为 920 通过、1 失败、5 忽略，唯一失败是 `text_tests::delete_limit_filters_before_counting_and_rejects_unsupported_shapes` 仍要求拒绝现已支持的合法有序 DELETE。将该反例改为缺失排序列，实际有序行为仍由原文件、Rust 正例和真实客户端覆盖。冻结产品二进制保持原 SHA 用于官方回放。

独立 `multi-autoinc-final-check.log` 的 `make check` 退出 2：Python、格式、Clippy、恢复特性、普通构建均通过，Rust 全量 1,962 通过、0 失败、60 忽略。Go `cmd/mors` 两项启动路由测试仍以“拒绝非主键自增”推断列存，因新增支持而失败；Go 其余包 race 通过。把两项路由测试改为在关闭服务后直接核验数据目录的列存布局，定向复验 `multi-autoinc-go-layout.log` 两项均通过。`multi-autoinc-go-tail-recheck.log` 使用同一原生库补验 Go 全包 race、vet 和冻结产品版本，退出 0。原 `make check` 的失败记录保留，调整后的布局测试和整段 Go 门禁复验通过。

范围内仍有 SQL、协议、认证授权、运维和集群待验。语句计数仅衡量各次原文件回放。
