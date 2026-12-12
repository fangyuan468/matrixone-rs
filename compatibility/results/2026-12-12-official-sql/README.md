# 固定 MO 官方回放开发记录

本轮是开发中间证据。完整回放、单文件定位和驱动验证分开统计。所有运行均使用独立临时数据库。绝不以多个构建的通过项合计作为验收结果。

## 身份与复现

工作树基点 `658c5d12611ef185c3ea557535b59ca00b4c064a`。MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`，官方测试器 `309a0ca650e0c55e90292767fd61e4976818d66d`，沿用仓库元数据和内置库清理补丁，差异 SHA-256 为 `7de6d54e64cfcde1f8181bf1d054facbf5e8c3dfe1efdc9fe2d0a218edf87812`。原始输入按 Git blob 核对，72 域、775 份 SQL、234 份 test、1009 份配对结果、296 个资源文件。另有无对应脚本的 `function/func_args_length.result`，不另算测试。清单 SHA-256 为 `71299af5b4e7bc5c0d3f6207a589ac34a0424b1415aa8a2745b68dbed456a355`。

在独立工作树指定固定源码路径、未使用过的标签和对应源码版本，普通构建使用以下命令。

```bash
make mo-tester
make build
shasum -a 256 bin/mors
python3 scripts/mo_regression_suite.py --mo-source "$MO_SOURCE" --label "$LABEL" --jobs 1 --timeout 90 --transaction-isolation REPEATABLE-READ
```

域级会话沿用脚本映射，UTC、6000 毫秒连接读取时限，比较元数据，上游忽略单列。单文件定位用 `python3 scripts/mo_regression.py --mo-source "$MO_SOURCE" --binary "$BIN" --scope "$FILE" --label "$PROBE" --transaction-isolation REPEATABLE-READ --timeout 90`，使用该入口默认会话。单文件只能和相同入口及身份配置的基线比较。

本地原始证据位于工作树 `target/mo-regression/<标签>` 和各域的三位编号子运行目录。输入复核、工具、构建、退出码及驱动日志在 `target/sql-goal/`。候选子目录保留基点、源码补丁及二进制哈希。日志可能包含测试器生成的会话信息，仅留在隔离目录。基线普通二进制 SHA-256 为 `8008a52edaca12e5c058228855b746f7dde9317769d556beb78fb6c6f6e87ec6`，标签 `main-658c5d12`。

## 第一批单文件定位

普通构建 `first` 的 SHA-256 为 `11bfc9d79c94fd18f92faae2da0227e6e20fba2a7d64f26020b2fe6fe7735358`。同输入、配置及报告总数下，以错误行号及重复次数核对[官方逐文件和逐语句变化](first-focused.json)。基线单文件标签前缀为 `red-658c5d12-`。新增匹配 56，失去匹配 0，新增整文件通过 0。

| 原件 | 基线匹配 / 差异 / 异常 | 候选匹配 / 差异 / 异常 | 剩余首差异行 |
| --- | --- | --- | --- |
| pessimistic_transaction/create_table.sql | 13 / 10 / 0 | 15 / 8 / 0 | 30 |
| tenant/clustertable.sql | 3 / 7 / 7 | 8 / 9 / 0 | 6 |
| zz_accesscontrol/account_restricted.sql | 4 / 8 / 113 | 53 / 72 / 0 | 4 |

最后一份另有上游忽略 1。账号注释修复前置建户失败后，原先无法执行的语句仍有语义差异。事务加列后的首差异是建表字符集。READ COMMITTED 下六项 TestTransactionDDL 对照从 5 项通过到 6 项通过。两版本交替重开用例验证旧账号读取、新注释回读、旧程序拒绝新记录以及新列和行重开，见 `first/retry.log`。第一次探针没有选库，已在独立临时库补选默认库重验。

Linux 容器内先用原代码和新增断言复现 1235。初次覆盖源码保留了比测试产物更早的时间戳，构建复用了旧程序，此轮作废。哈希核对和刷新后，账号目录 8 项、账号故障父测试 3 项均通过，另有 1 个 v7 专用测试和 3 个子进程夹具未独立执行。私有加列定向测试通过。扩展强杀夹具缺少 ALTER 权限，拒绝码 20101，后续保留原权限路径，单独授予扩展场景所需权限。

## 第二批的根因

`ddl/drop_if_exists.sql` 的基线单文件运行有 27 匹配、4 差异、2 异常。第 56、57、61 行用到了故障注入函数，仍须实现实际语义。第 60 行 DROP 返回 1235 后，第 62、64 行超时。固定 MO 在 `pkg/vm/engine/disttae/txn_database.go` 记录删除，在 `txn.go` 按表标识管理事务中删除与语句回滚。内核实现和限制见 [ADR 0178](../../../docs/adr/0178-rocksdb-column-engine.md)。表级 utf8 和 utf8_bin 声明依据固定 MO 的 `mysql_sql.y:9807–9811` 与 `pkg/sql/plan/build_ddl.go:907–918`，不改变存储编码或表达式的排序规则绑定。

## main 全量基线

[汇总与身份](main-658c5d12-summary.json)、[逐域退出码](main-658c5d12-domains.tsv)、[原件及首差异](main-658c5d12-files.tsv) 均来自同一普通构建，回放退出 1。输入复核前后一致。72 域中 5 通过，62 报差异，5 域超时阻塞。dml、function、optimistic、optimizer、pessimistic_transaction 没有完整报告。1009 份原件中 112 通过、404 失败、122 仅异常、365 未报告、6 上游忽略。367 份存在基础设施阻塞，和文件状态有交集。无比较的 493 份包含忽略和未报告项。已报告 67452 条中 34400 匹配、13537 差异、19141 异常、374 忽略。未报告域不推算语句。snapshot 有 14810 条异常。后续回放从中断前的首个真实错误着手。

## 第二批验证

普通构建 second 的 SHA-256 为 `de480c64596ddbf096a53a3008c9e5067534b68d15b9868a369e3a13c9ceb5fd`。相同域配置单独回放 ddl，见 [52 份原件增退与行号](second-ddl-delta.tsv)。原为 0 通过、21 失败、25 仅异常、6 上游忽略，现为 5 通过、41 失败、0 仅异常、6 上游忽略。匹配 / 差异 / 异常 / 忽略从 3634 / 1345 / 2273 / 90 到 5138 / 2111 / 3 / 90，新增匹配 1504，失去匹配 0。新增通过 index_metadata、primary_key_transfer、secondary_index_alter、secondary_index_create、secondary_index_delete 五份 SQL。其余域未用该构建全跑。Linux 定向字符集和事务建表测试 1 + 16 项通过。make check 并行链接时容器 OOM，退出 2，未通过。此轮没有执行后续强杀门禁。

## 第三批定位

普通构建 third 的 SHA-256 为 `1b1fc3ec9a14812ee1f08239aa0c5bf756f9d01974f65e42975ea35441b0014e`。[单文件变化](third-focused.json) 中三份原件共新增匹配 29 条，失去匹配 1 条，无新增整份通过。pessimistic_transaction/create_table.sql 第 65 行从前置建表失败后的空库删除变成含列存表的事务删库，服务的空暂存写集仍被拒绝。快照单文件从 10 / 3 / 21 到 27 / 3 / 4，剩余异常从同名重建后凭据不一致开始。Linux 隔离目录定向测试通过 17 项事务建表和 2 项快照。临时客户端验证见 target/sql-goal/ 下的 wire1 记录。同一构建独立运行两份 restore_dropped_account_with_cluster 原件，分别为 175 / 4 / 25 和 169 / 6 / 22。首个真实差异是含外键表的快照被拒绝。

## 第三版正式全量与第四版单跑

[交接及恢复执行](../../../docs/mo-regression-handoff.md)记录运行中的构建、接手检查及未完成项。third-full 原始输入前后核验一致，退出 1。[汇总](third-full-summary.json)、[各域](third-full-domains.tsv)、[各文件](third-full-files.tsv)和[与 main 的同口径逐语句增退](third-full-against-main-658c5d12-delta.tsv)已归档。5 域通过、62 域失败、5 域阻塞。119 份通过、433 失败、86 仅异常、365 未报告、6 上游忽略。67452 条已报告语句中 36318 匹配、14471 差异、16289 异常、374 忽略。共有 644 份可比较，增加 1932 条匹配，失去 14 条。新增通过上列 5 份 DDL 和 tenant/pub_sub1.sql、tenant/role.test，已通过文件退化 0。另有 [365 份未报告](third-full-against-main-658c5d12-missing.tsv)，退化状态未知。

失去匹配的首个超时在 disttae/mo_table_stats/mo_table_stats3.sql 第 11 行、fulltext/fulltext_bm25.sql 第 411 行、operator/in_range_operator.sql 第 539 行、prepare/prepare.test 第 402 行、qexec/sort_spill.sql 第 12 行、window/window.sql 第 1128 行。全部为 6000 毫秒，另有 prepare 后续 7 条和 qexec 后续 1 条缺对象或预处理语句。原因待验证。tenant 域异常从 448 降至 0，snapshot 域仍有 68 份零比较，zz_accesscontrol 在 alter_account.sql 中断。

第四版普通构建 SHA-256 为 `7715e595b4cfb583e48062a45dc43a77429940fd7fc7eedf2b10ca5003b53b7b`。见[单文件](fourth-focused.json)和[独立 snapshot 域](fourth-snapshot-delta.tsv)。三个原件相对 main 新增 33 条匹配，失去 0。pessimistic_transaction/create_table.sql 首次 23/23，另两份均无异常。账号恢复原件余下第 5、29、39、63 行 SHOW ACCOUNTS。域级 17706 条语句分别为 2344 匹配、752 差异、14610 异常、0 忽略，相对 main 新增 198 匹配，失去 0。仍有 67 份零比较，首个异常文件前置错误是第 307 行快照拒绝外键。第四版没有全套结论。真实驱动六项和 `target/sql-goal/fourth-wire1.log` 中凭据替换、拒绝旧凭据、双连接及重开均通过。Linux 定向 18 项建表、2 项快照测试通过。

## 第五批单域

第五版普通构建 SHA-256 为 `173116584b807bac97c326207868d357adffcbc71f6f89a46050102826cdecb8`，源码补丁 SHA-256 为 `0a9263f51b21c9ec2271f33a1a34a7a14fcb056c853e5f53e007dfe7f4aee3e2`。仅回放 snapshot 域及七份独立原件，其余域无该版全套成绩。[域内 77 份变化](fifth-snapshot-delta.tsv)相对 main 新增匹配 4602、失去 0。1 份通过、34 失败、42 仅异常、未报告和忽略均 0。原通过的 restore_cluster_simple.sql 保持 420/420，整份新增通过和退化均 0。17706 条中 6748 匹配、2187 差异、8771 异常、0 忽略。上次单域零比较为 67 份。下一处登录中断源于 restore_dropped_account.sql 第 115 行带视图的库不能创建快照。

[三份原件](fifth-focused.json)相对 main 单文件新增匹配 33、失去 0。另四份集群原件与第三版独立运行相比，[删除账号](fifth-restore_dropped_account_with_cluster-delta.tsv)和[变体](fifth-restore_dropped_account_with_cluster_2-delta.tsv)分别达到 202/204 和 195/197，[定向恢复](fifth-resore_account_using_cluster_sp-delta.tsv)和[目标新账号](fifth-resore_account_using_cluster_sp_to_new-delta.tsv)为 302/381 和 311/390。合计新增 89 条匹配，失去 0，异常 0，均未整份通过。独立运行不能和域内新增匹配相加。

## 第六至八批定向验证

Linux 专用调试服务 SHA-256 为 `75272c6957bc4d13cd7590b3f4d4eb83d7e65a8c5c4ebb353e2a82e7731e79e3`。以下两个域均退出 1，仅用于定位，不参与普通构建验收。固定源码、原件、资源、测试器及补丁在独立无网络容器内核对。日志及退出码在 `target/sql-goal/seventh-debug-*`，原始报告位于 `target/mo-regression/seventh-debug-*/`。

- [zz_accesscontrol](seventh-debug-zz-delta.tsv) 26 份中通过 6、失败 20、仅异常及未报告 0。1525 匹配、389 差异、0 异常、17 忽略。对照第三版全套同域增加 1231 条匹配，失去 0。新增通过 alter_account_prepare、grant_privs_truncate、grant_view_nested_security、grant_view_non_sys 和 role_rule。alter_account.sql 单独运行 75 匹配、31 差异、0 异常。
- [snapshot](seventh-debug-snapshot-delta.tsv) 77 份中通过 1、失败 34、仅异常 42、未报告 0。7048 匹配、2039 差异、8619 异常、0 忽略。相对第五版 macOS 普通构建单域多 305 条匹配，失去 5 条。cluster_level_snapshot_restore_to_nonsys_account.sql 第 56 行发生 6000 毫秒超时，另失去第 62 至 65 行。单跑 restore_dropped_account.sql 为 206/36/0，整域为 181/34/27。两种运行的发布状态不同。两域没有新增忽略或文件退化，其余 70 域未回放。

第六批 Linux 账号目录通过 9 项，旧读者 v7 一项因缺少二进制未执行。4 项父测试覆盖提交前注入、提交前后强杀等，4 个子进程夹具由父测试启动。Go 初次调试运行遇到旧断言与 ADR 0015 及角色测试冲突，改为检查显式 public 身份并拒绝建库，登录及角色撤销两项通过。第七批视图恢复初次失败后修复快照分派，3 项定向通过。第八批列存 5 项通过，含强杀。第八批从通配符且单列主键扩展到能证明键唯一的序列投影，保留重复键检查。固定 MO 的 WriteBatch 和 dumpBatchLocked 为按批写入的实现参考，决策见 ADR 0178。尚无普通构建性能结论。

## 第九批发布关系恢复

调试二进制 SHA-256 为 `1c4b7dd75f77fc70c47ed02103ec746f51cfaf72ea611c78490d9ad59bde42a1`。Linux 的 11 项内核恢复测试和 28 个调试插桩服务强杀子测试均通过，含新增的发布、集群成员、视图及登录检查。`target/sql-goal/ninth-pubs.log` 与 `ninth-debug-kill.log` 对应退出码均为 0。独立原件域 `ninth-debug-snapshot` 超时退出 1，测试器为 143。77 份未报告，语句统计与增退未知。日志记录已启动 41 份，不能按这些记录补计完成。第七版的第 356 行阻断后本次日志可追到第 400 行。仍有第 56 行 DELETE 的 6000 毫秒连接超时。不能合并两次同域结果。

第九批候选副本初核有两处测试文件不同，分别是 relation_snapshots.rs 格式和 transaction_add_column_test.go 缺少第四版的新测试。调试服务产品源码及强杀用例相同。两个文件补齐后在 /candidate3、/ordinary9 逐文件 SHA-256 复核全部 44 份源码变更，记录位于 `target/sql-goal/ninth-debug/{changed.sha256,candidate-recheck.log,ordinary-check.log}`，变更清单 SHA-256 为 `6df9265cde1ca1c3019c8ab1968a386b389e9504b6a5d718aeb83259a3cc3b4a`。make inventory 和 cargo fmt 检查均退出 0。第九版独立 Linux 普通构建开始于上海时间 21:00，使用仓库 make build、锁定依赖、独立 target 和两路编译。尚无该版普通构建全量结果。

## 第十至十二批批量写和格式升级

接续核验已比对输入清单和测试器补丁，第五版普通产物及补丁 SHA-256 复核通过，驱动 6 项通过。第四版 check 日志中的 183 条 Rust 结果汇总含 2007 项通过、99 项忽略、0 失败，包含子进程输出，不等同独立用例数。check 本身没有成功退出记录，restore 和 normal 无退出码。第九版 Linux 普通构建退出 2，rustc 收到 SIGKILL。串行重试未留退出码，容器 oom_kill 再增 1，无可用普通产物。不得将调试强杀计入正式门禁。

第十批的首次 cargo 命令给出两个过滤参数，退出 1，没有执行测试。修正后 tenth-stream 15 项通过。调试服务 `3d8799c3c0261289fdb25e0e33f0041a492a969ad404c578fa6ca1abebbc9d60` 的 blockfilter.test 匹配 / 差异 / 异常为 10 / 43 / 2，集群快照定向恢复为 270 / 33 / 2。第九、第十批 Linux 调试服务同一 composite-probe.py 的 131072 行插入分别为 1.5825、1.1418 秒，百万行均超过 6 秒。单次探针无性能放行结论。

第十一批增加隐藏行号块，eleventh-a 两项通过。接手冻结变更清单摘要为 `040e4a7efeb39b6b66594b646681de6693ae976aa5b465dd5676f23c27f6b15e`。第十二批 `resume12/changed.sha256` 的 SHA-256 为 `8b02aa0b965b705d4edd7cff5814777cc58b43b93b6cf41f060b6c584828e601`，含未跟踪代码。格式发布先前直接写入 89，跨表保留旧命名快照时仍返回 8192 行成功。修正后在跨越 88 时先调用 upgrade_snapshot_format，拒绝不安全升级。重开确认未写入，释放旧保护后可重新写入。独立 Linux 容器 /candidate3 执行以下命令，日志及退出码在 target/sql-goal/resume12，red 退出 101，green 退出 0，8 项通过，make inventory 退出 0。

```bash
export CARGO_TARGET_DIR=/candidate3/target CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_BUILD_JOBS=1
cargo test --locked -p mors-kernel --lib -- hidden_block legacy_named_root column_insert_select_stream_process_kill_recovery overlapping_composite_keys column_insert_select_compound_keys
```

### 第十二版普通构建与第十三批定向核验

第十二版普通程序 SHA-256 为 `27b84624de427fbe564408917e405c1ea9a929bf26e4d737a727e937a4819e17`，含未跟踪源码的补丁为 `ec85bde5c1e66c98a4a9772c1e51a24ee06539f2883da3cc4db78d6cbc511978`。见 `target/sql-goal/resume12/run.sh`、`twelfth/sha256` 和同前缀 log、exit。inventory 655 文件，事务 DDL 驱动 6 项通过。下表只列独立原件和独立域。

| 范围 | 匹配 | 差异 | 异常 | 忽略 |
| --- | ---: | ---: | ---: | ---: |
| snapshot/cluster/restore_dropped_account_with_account_sp.sql | 30 | 4 | 0 | 0 |
| snapshot/restore_dropped_account.sql | 206 | 36 | 0 | 0 |
| snapshot/cluster_level_snapshot_restore_to_nonsys_account.sql | 283 | 22 | 0 | 0 |
| pessimistic_transaction/create_table.sql | 23 | 0 | 0 | 0 |
| optimizer/blockfilter.test | 22 | 32 | 1 | 0 |
| dml/delete/delete.test | 308 | 14 | 4 | 22 |
| snapshot | 9541 | 2375 | 5790 | 0 |
| zz_accesscontrol | 1525 | 389 | 0 | 17 |

snapshot 单域文件 1 通过、52 失败、24 仅异常，较第五版增加 2793 条匹配。zz_accesscontrol 单域 6 通过、20 失败，较第三版增加 1231 条匹配。两组均无匹配损失，详见 twelfth-snapshot-delta.tsv 和 twelfth-zz-delta.tsv。snapshot_restore_keyword.sql 第 7 行会话指令带空格，固定测试器 ScriptParser.java:183 未识别该字段，Executor.java:612 采用默认值，与建户值不符。第 8 行连接失败后出现成片异常。保留原始文件、测试器和认证规则。

相同 composite-probe.py 的百万复合键写入第四版在 6.0012 秒报 2013，第十二版为 2.2756 秒，计数、点查、值一致性和重复键检查通过。单次诊断，未作性能承诺。twelfth-hidden 验证旧读者拒绝格式 89、新读者重开 131072 行及求和。twelfth-append 用快照隔离假设检查悲观 RC 服务，断言失败。按 ADR 0181 区分显示级别和执行策略，twelfth-append-rc 检查已提交可见性、重复拒绝和删除后行数，退出 0。twelfth-delete-probe 的双连接事务自插入至 32768 行后，大范围 DELETE 在 6.0001 秒报 2013。

第十三批文本日期时间序列流式写入，见 ADR 0178。thirteenth-red 退出 101，thirteenth-stream 8 项、thirteenth-series 6 项通过。修正把合法版本 89 当未来格式的反例，新增实际隐藏块在声明 88 时拒读检查，thirteenth-format 4 项通过。thirteenth-gate 的 check 退出 2，Clippy 拒绝测试中显式 drop 非 Drop 值。移除此行后 thirteenth-b-gate 的 changed.sha256 摘要为 `6ea310227db2f090b9012cfe389a9245cf39fdb278ca3368db645822d9b20ce0`，tree.sha256 核验 667 项。第四版容器编译再次发生 OOM，未取得门禁退出码。第十三批仅在 Linux 门禁容器 /work/.cargo/config.toml 指定 mors-kernel 的 release codegen-units=16 控制编译峰值，详见 thirteenth-gate/compiler.log 和 thirteenth-b-gate/gates.sh。普通回放使用仓库配置，分开登记。

### 第十二版正式全套

[汇总](twelfth-full-summary.json) · [72 域](twelfth-full-domains.tsv) · [1009 份文件](twelfth-full-files.tsv) · [与第三版逐行比较](twelfth-full-against-third-full-delta.tsv) · [共同未报告范围](twelfth-full-against-third-full-missing.tsv) · [与 main 比较](twelfth-full-against-main-658c5d12-delta.tsv)

`target/sql-goal/resume12/run.sh` 在回放前后核对输入，冻结的 twelfth-full/mors 与第十二版普通产物逐字节一致。套件和外层脚本均退出 1。5 域通过、62 失败、5 阻塞。125 文件通过、488 失败、25 仅异常、365 未报告、6 上游忽略。已报告 67452 条，44986 匹配、16288 差异、5804 异常、374 忽略。snapshot 正式文件状态为 1 通过、51 失败、25 仅异常，独立域另列。dml 退出 1 且缺报告，function、optimistic、optimizer、pessimistic_transaction 达 90 秒，分别缺 49、231、22、21、42 份。原始证据在 target/mo-regression/twelfth-full 及 twelfth-full-000 至 071。

与第三版共同有记录的 644 份中新增通过 6 份，原通过文件损失 0，新增匹配 8669、失去 1。与 main 新增通过 13 份，原通过文件损失 0，新增匹配 10587、失去 1。两组损失均为 subquery/subquery-with-in.sql 第 1123 行。第 1122 行向带二级索引的表插入十万行恢复匹配，随后 UPDATE 首次超时，不能宣称零退化。未报告的 365 份无法评估。

### 第十三至十六批独立验证

以下 SHA-256、命令和日志均在本工作树 target/sql-goal，原件在 target/mo-regression 同名目录。单文件数值按匹配 / 差异 / 异常 / 忽略列出。原始范围不计入正式套件。

- thirteenth-b 普通二进制 `43064e8751dc770a7e3727d201c85d23efd9ea35ac8daeab9c2a4bbf1a3be2f8`，tree.sha256 的摘要为 `acae8a7ada752ccd985a3ed8bd9eab8d724926ec2e2fd3ec0110566d30edce1f`。blockfilter 24 / 31 / 0 / 0，第 75 行时间序列超时消除。table_func_generate_series 55 / 0 / 1 / 0，第 44 行超时。thirteenth-lib 927 通过、1 失败、45 忽略，thirteenth-cold 独立复现 round18_tests.rs 第 377 行手动封块失败，自动提交已直接发布冷块。thirteenth-b-gate/check.log 亦复现此失败。
- 第十四批在测试夹具中用显式事务准备热行，保留全部手工封块和连接断言。fourteenth-red 退出 101，64 个命中触发 64 次隐藏行号列解码。改为按表和当前读视图验证连续行号、统一版本，发布阶段也复用验证，保留逐行锁、版本及覆盖检查。无排序的简单列式 DELETE 在扫描时保留命中行。fourteenth-green 8 项通过，普通库 Clippy 暴露仅测试可见的解码函数，改用单个无符号字段的严格解码。fourteenth-b-green 9 项通过，batch14b 的 fmt、clippy、inventory 退出 0。
- fourteenth 的构建后源码清单不符，fourteenth-b 的依赖文件仍指向历史冻结目录，均作废。移出过期的两个 crate 编译指纹，确认重新编译并检查依赖来源。有效普通程序 fourteenth-c 为 `ecd1b81853aca3cf434eeee27c4dcf50e78875dcb3d791506d6d7593033ee4e9`，源码补丁 `0b4fc38ced9f59cbda64a98e9a7b27a2cb26871478fb39f99369072cacf2f3cc`。见 batch14b/ordinary-c.sh。delete 310 / 12 / 4 / 22，超时在 191、196、215、224 行，subquery-with-in 713 / 0 / 1 / 21，blockfilter 24 / 31 / 0 / 0，func_aggr_count 170 / 18 / 0 / 0，func_aggr_max 216 / 10 / 0 / 2，func_aggr_min 56 / 8 / 0 / 7。双连接探针 DELETE 32764 行用时 5.3708 秒，私有 COUNT 随后超时。fourteenth-c-delete-profile 的两个采样分别命中 column_row_by_key 和 column_row_by_id 反复解码同一私有片段。第十二版正式 dml 缺报告由第 375 行超时后测试器尝试重连已删除的库引起。
- 第十五批按固定 MO mysql_sql.y 中的 insert_data 和 select_with_parens 处理无外层子句的括号查询。原始单层语法修前返回 1235，外层 LIMIT 不得被丢弃，双层无列名的写法仍在解析器报 1064。宽文本原先未命中发布失败注入。fifteenth-green 11 项通过，batch15 的 fmt、clippy、inventory 退出 0。fifteenth 普通程序 `e1123b78515164930b1a380f2190e5b8b89cc74a9fd05e9f137313e8d8029f10`，源码补丁 `6b193ac37e149cadb3eca7eea9b290d32f8504131c797a981e800dbf86124179`。delete 309 / 13 / 4 / 22，第 346 行恢复，214、223 行再次超时。blockfilter 24 / 31 / 0 / 0。table_func_generate_series 54 / 1 / 1 / 0，第 44 行仍超时，第 45 行匹配损失。batch15/profile.py 合成同规模写入，6.0012 秒超时，fifteenth-wide-profile/wide.sample 确认已走流式块写入，热点为同步和变长键编码。
- 第十六批 batch16/changed.sha256 摘要 `9eb2d8559d796e1b6bf0acd647a0bf29cad96d866234b64680450dfb861f49ee`。sixteenth-red 退出 101。相同的 23 个私有片段，删除读取由 262 次降到 16 次，事务内计数由 1815 次降到 53 次，采用已有片段读取计数器。sixteenth-green 16 通过、1 忽略。batch16 的 fmt、clippy、inventory 退出 0。强杀与全量待验证。
- sixteenth-large 显式运行 column_sql_spills_more_than_65536_rows 通过。sixteenth 普通程序 `a8eab3f74955b0d05670d43beba1c9a3276abc52503ac9f09ad6248b7236c620`，补丁 `d685e63935ef3fa3f18c458520661b2bf391e41f6d68c0efceaea832d4145d8f`。双连接探针两次删除 32764 行分别用时 0.1003、0.0983 秒，事务内 4 行、其他连接 16384 行，回滚和提交后分别为 16384 和 4 行。delete 318 / 8 / 0 / 22，第 198 行归并预算拒绝，第 199 行计数失配。table_func_generate_series 56 / 0 / 0 / 0。三份聚合与 fourteenth-c 统计相同。thirteenth-b-gate/check 退出 2，927 通过、1 失败、45 忽略，未执行后续强杀和普通重建。
- 第十七批 batch17/changed.sha256 摘要 `36924efb1b7a9b868c22dd6d71232d5160086603f40d86b0814a58ec7ef04b81`。固定 MO func_builtin.go 的 builtInRepeat 生成字符串，保留原赋值和空值处理。参照变长列的连续字节存储方式，无零排序键按切片复制。seventeenth-red 宽文本压缩后落盘对象实际 3，预期 2。预留隐藏列和单元格数组开销后 seventeenth-green 30 通过，覆盖读回、回退、故障、重开、连接夹具和格式。batch17 的 fmt、clippy、inventory 均退出 0。seventeenth-gate/tree.sha256 校验 667 项，/work 单独设置 release 的 mors-kernel codegen-units=16，避免与宿主普通回放混计。
- seventeenth 普通程序 `5df7160ac38a301e5a3394ed65ef72c40464f337c9e83b3f4f368b7cb4597e39`，补丁 `d63002bfd216aacedbf8757b143bc2a86cd2285c0089f26b9c1df329a4d2a949`。batch17/ordinary.sh 的真实驱动通过，五份独立原件与 sixteenth 各项统计一致。相同 batch15/profile.py 合成 20 万行、每行 4500 字节文本，seventeenth-wide-profile.log 记录写入 1.8005 秒、计数 0.0103 秒。与 fifteenth 同限时，未减少同步。宿主同时有容器任务，耗时仅为定位证据。
- seventeenth-dml 单域退出 1，90.40 秒，tester 143，日志到 insert/not_null_check.sql，49 份无正式报告。seventeenth-indexed-profile.log 的十万行二级索引表插入 2.5129 秒，UPDATE 6.0014 秒超时。主线程 866 个样本中 299 个命中 View::column_table。
- batch18/changed.sha256 摘要 `bd7113c72f9a91a57389488c7812e81d9ae28292210bc75c79b3fc9a85036c80`。eighteenth-red 在 1024 字节归并预算下拒绝稀疏覆盖提交，eighteenth-first 通过。eighteenth-green 中私有片段损坏误触发停库。分开提交预检与读取错误处理后，eighteenth-b-green 40 通过，覆盖跨表拒绝、损坏、保存点、未知结果停库、重开、加载和恢复。fmt、clippy、inventory 均退出 0。

### 第十八至二十批

- 第十八版普通程序 `0594530dd4d3c47f6f8e7b9158f50be1617379029ab1c7f033e079e4eaa6ee73`，含新增文件的补丁 `5d0ffd631e60352d505f9e19117a1792bdbfd05bd8c8f24af174a69066151618`。batch18/ordinary.sh 驱动通过。eighteenth-sparse-probe.log 中 4194304 行基表追加相同数量并删除 1024 行，写者 8387584 行，旁路 4194304 行。回滚正确，第二轮提交 5.7068 秒，重开 8387584 行，已删除键查得 0 行。delete 320 / 6 / 0 / 22，恢复第 198、199 行。table_func_generate_series 56 / 0 / 0 / 0，subquery-with-in 713 / 0 / 1 / 21。
- 第十九批 batch19/changed.sha256 摘要 `d72a49268aa2a39ce2a302146ab0d0627cbcae594685cbd0bf3d4d0b564e4e7b`。参考固定 MO build_dml_util.go 的 buildUpdatePlans，目标布局和键从逐行解析改为按写视图解析。nineteenth-red 两行与 128 行查询布局 6 次和 132 次，修复后相同。nineteenth-green 11 通过、1 子进程忽略，nineteenth-index-recovery 父测试通过。fmt、clippy、inventory 均退出 0。
- 第十九版普通程序 `bde0a6c13a0bc97c6b8a11471759e4656a7f5f878d18eb9f4bacdccbf1d22319`，含新增文件的补丁 `0711c432c691f7be92b87097a7d078ef88f20502e1343b3edac5890b9c61d47d`。batch19/profile.py 与十七版相同负载，十万行更新 4.0851 秒，索引新旧值及重开通过。batch19/ordinary.sh 驱动通过，subquery-with-in 714 / 0 / 0 / 21，delete 与 table_func_generate_series 同十八版。正式回放单列。
- 第二十批 batch20/changed.sha256 摘要 `c5345823762cda908855a71dfe2a2dfe29fb6e4edca718949e1962da775c93f0`。对照固定 MO scanner.go 和 mysql_sql.y 的 PIPE_CONCAT。twentieth-red 拒绝双竖线，twentieth-green 字符串集成测试 24 项通过，fmt、clippy、inventory 退出 0。未另建普通候选。

### 第十九版正式全套

[汇总与身份](nineteenth-full-summary.json) · [逐域](nineteenth-full-domains.tsv) · [逐文件](nineteenth-full-files.tsv) · [相对第十二版](nineteenth-full-against-twelfth-full-delta.tsv) · [不可比域](nineteenth-full-against-twelfth-full-missing.tsv) · [相对 main](nineteenth-full-against-main-658c5d12-delta.tsv) · [与 main 不可比域](nineteenth-full-against-main-658c5d12-missing.tsv)

batch19/full.sh 使用上文的正式命令，jobs 1、REPEATABLE-READ、域 90 秒、socket 6000 毫秒。普通程序与十九版冻结件一致，输入前后校验相同。nineteenth-full.exit 为 1。72 域通过 / 失败 / 阻塞 5 / 63 / 4。文件通过 / 失败 / 仅异常 / 未报告 226 / 616 / 25 / 134。6 份 ddl 被上游整份跳过，function/func_datetime_todate.test 的 61 条均在上游 #3203 忽略区间，function/udf.sql 无语句。语句匹配 / 差异 / 异常 / 忽略 56083 / 19864 / 5804 / 599。日志有 31 条 6000 毫秒超时记录，含未出报告的域。原本地汇总脚本假定整份跳过与全部忽略等同，断言失败。report19.py 从未修改的 files.json 和 domains.json 分别验证整份跳过清单、全语句忽略和空脚本，再导出官方记录的状态。

两组差分均有 644 份同口径报告。相对 main 新增 14 份通过、10589 条匹配，无可比损失。相对第十二版新增 subquery-with-in 一份通过、4 条匹配，无整份通过损失，fulltext/fulltext.sql 第 450 行失去匹配。function 首次取得可比域之外的 231 份报告，其中 100 份通过、129 份失败、1 份全部语句忽略、1 份无语句。其他域不据此推断没有退化。

DML 的 delete.test 和 delete_workspace.sql 分别 51.838 和 18.973 秒，至 insert_ignore.sql 达限时。optimistic、optimizer 和 pessimistic_transaction 同样超时。pessimistic_transaction/vector 下两份 vector_hnsw 异步原件各在第 27、50 行等待 15、20 秒，vector_ivf_async.sql 第 28、51 行等待 5、60 秒。仅未忽略区段已要求 135 秒。固定 MO func_unary.go 的 sleepSeconds 等待 time.After 或返回中断，nineteenth-full-032 的六秒超时已核对。本轮未调整限时、忽略规则或等待语义。

### 第二十一至二十三批

- batch21/changed.sha256 摘要 `67a56152d6c0e51031607066f77df6a4a9925f6485a1ee5e7b99498acf9b48b5`。twentyfirst-red 返回 1235，twentyfirst-first 暴露默认夹具为行存，补列存验证并保留原权限测试。twentyfirst-filter-red 复现 WHERE 拒绝，twentyfirst-filter 26 通过。普通程序 `28b78460edafd5fb70a3db15332b63753efa166f37bbea9b58118742ec7a33da`，补丁 `b5f4bb87e67d146f554ec628c88f262b28ecc6a00958573ec5101529895bf1b8`。驱动通过。delete 326 / 0 / 0 / 22，func_aggr_count 178 / 10 / 0 / 0，select 264 / 19 / 0 / 0，builtin 218 / 29 / 0 / 0，func_string_concat_ws 53 / 0 / 0 / 0，subquery-with-in 714 / 0 / 0 / 21。
- batch22/changed.sha256 摘要 `d9623f52529f60aef9e90fd8390784a7709a3267d6deaf495db08852802b7f27`。nineteenth-sparse-profile/delete.sample 中两条扫描路径各有 121 和 102 个样本命中 expr::eval，共 356 个主线程样本。参考固定 MO colexec/filter/filter.go 的 Prepare，流式 DELETE 按语句编译过滤条件，过滤后构造写键。twentysecond-red 从 130 个写键降至 2 个，twentysecond-first 6 通过。该探针使用 2097152 行，提交未达到隐藏行号块阈值，逐行提交超时，独立待修。
- seventeenth-gate/check.exit 为 2，内核库 934 通过、45 忽略，后续 derived_tables 集成测试栈溢出，未执行强杀和普通重建。twentysecond-derived 同样 SIGABRT。twentythird-trace-b 定位到超深派生表，默认栈下分类器单帧约 156 KiB。单独编译嵌套 SQL 已能通过，带 Session 的调用出错。拆出 SELECT 分类后 twentythird-derived 6 通过，twentythird-select 3 通过，twentythird-adjacent 82 通过、1 忽略。三批 fmt、clippy、inventory 均为 0。
- batch23/changed.sha256 摘要 `ff71c8e788f7356fe20a9e2193c1f689ba9bff974ddd547679b4708cccd28e6d`。普通程序 `c4a99ea1b6cfe6b06d22cf20f46c9c01595c1132593180484060845bb1dde160`，补丁 `aabbe7a53a042f86f6ed74124ae0e7ddeb5c83fe8a4396cfce6aa36905c767aa`。驱动通过。delete、func_aggr_count、subquery-with-in 单跑与第二十一版相同。batch18/sparse.py 同规模同设置下，删除由 4.7813、4.7341 秒降至 1.2307、1.2410 秒，提交 5.5502 秒，重开行数及已删除键复核正确。仅用于定位。twentythird-gate 已核对 667 项源码，在独立 /work 运行。

twentythird-dml 独立域退出 1，tester 143，49 份均未正式报告。delete.test 用时 44.493 秒，日志中 delete_workspace.sql 第 7 行、insert_ignore.sql 第 76 行、not_null_check.sql 第 25 行有六秒超时记录。

第二十四批 batch24/changed.sha256 摘要 `c508763a6f2d45536653f7a4b7bc7694076a212e83799ea35ddf04420b07b357`。twentyfourth-red 显示带可空列与 ngram 的整数序列绕过批量发布故障注入。twentyfourth-first 12 通过，覆盖宽度不足回退、普通倒排维护、ngram 读回、隐藏行号、强杀及重开。

第二十四版普通程序 `a00a8653a399208d50bbcdf288b6fcf1533cdf4864ee5e1d1f30613852f0e4d6`，补丁 `1bf2737968145ca4e95772263c7ac1bdd8082c622af9dce49159daa5b7c14e02`。batch24 中 inventory、fmt、Clippy、ordinary 及真实驱动均退出 0。以下依次为匹配 / 差异 / 异常 / 忽略，逐件见 target/mo-regression/twentyfourth-*/summary.json。fulltext 171 / 39 / 1 / 0、fulltext_bm25 156 / 38 / 1 / 0、gojieba 39 / 144 / 1 / 0、hint 90 / 40 / 0 / 0 各退出 1。table_func_generate_series 56 / 0 / 0 / 0、delete 326 / 0 / 0 / 22 各退出 0。原全量退化行 450 在单跑恢复，不能改记正式结果。

第二十五版 batch25/changed.sha256 摘要 `3387f07b8528732772f40bf63cbd6677e5d6341d07809a864c2113f191426acb`，普通程序 `b7c614938c9b677f49a6d289613c88e19708c22ab8bc357e6a19be8d46ca29bc`，补丁 `ec9412d23aaad1df533c540623e83daaaa7ca840ec1d37d00ce2de25cc7f8aed`。twentyfifth-red 未命中块发布故障，twentyfifth-first 10 项通过。inventory、fmt、Clippy、ordinary、驱动与 twentyfifth-sparse-profile 退出 0。用 batch22/profile.py 对照 nineteenth-sparse-profile，原提交超时，347 个样本中 279 命中 RowPublisher::apply。新程序相同双连接追加 2097152 行、删除 512 行，外部读到 2097152，回滚后相同。第二轮提交 2.6877 秒，重开 4193792 行，被删行计数 0。delete 退出 0，326 / 0 / 0 / 22。delete_workspace 退出 1，16 / 3 / 0 / 0，差异均为故障注入。

第二十六版 batch26/changed.sha256 摘要 `15eec1e4f72c936306be45f9d98a5eed243f06849f7a5422743f84934ebb911b`。twentyfourth-series-profile 的 200 万行写入 3.1512 秒，464 个执行样本中 390 在 flush_batch，288 在 persist_sorted_chunks。参考固定 MO pkg/container/vector 的 AppendFixed 和 AppendBytes。改前逐行复制主键和按列复制 Cell，每值重新建排序键、Bloom 键和数据缓冲。改后借用单元，复用排序键并直接追加列数据。batch26/fixture.py 临时输出九种类型各带和不带 Bloom 的复合键、列、统计，before.hex 与 after.hex 均为 `53fe729669b85761155eae5e873c375e029d9142e28f2818ca60eb75de6d3f45`。移除临时输出后 twentysixth-first 45 项通过，inventory 退出 0，655 文件，format.rs 2687 行、bulk_load.rs 2543 行，逐文件见 docs/code-size-report.md。

第二十六版普通 `37ed9cd1b6439beca71d52a783178707521fd378d86c91616dcb1b89e992fcc3`，补丁 `a160e50eabd3c18760f5d7a7ba9bf5f0fb44565c85c9696b541f6126c2bcceb9`。twentysixth-series-profile 写入 2.6829 秒。三份全文和 hint 统计同第二十四版，delete 和 delete_workspace 同第二十五版。

第二十七版 batch27 清单 `ac9e316b4255054dc71048d3581f1aea54dbe22b10cc1dfb237e699c9413758a`，普通 `a2eb1dad82a0a3dd144fad642e7df1185c51905ec805652fc4b06be93b450720`，补丁 `262b5bef4b7a2628a159365afa2b8d583328d73852187ca32e6f689ea1fcf9de`。twentyseventh-red 原路径未命中发布注入，green 通过，first 24 项通过。对照固定 MO dedupjoin/join.go 的 Node_IGNORE，热主键按候选区间定位后复用同快照的逐键版本判断。batch27/profile.py 200 万行 2.9767 秒，新增 1999996，四个旧值保留，删除键重插，重开计数正确。独立 insert_ignore 退出 1，39 / 4 / 1 / 14，generate_series 退出 0，56 / 0 / 0 / 0。

第二十八版 batch28 清单 `3737e6ced57ae50dfb3fffc41ff7dcb4abe4494a40d30e2a3a40b6490b5078c0`，普通 `4850482f2e3709bec759ede9e31876e08801ed9a2b82cddd20bbb91401747b07`，补丁 `98739b90b1f5d3a048017c1d7663d4550175c7552b740ed259ea39cb2d044afa`。第二十六版 410 个执行样本有 154、136 个在文件和目录同步。沿用 RocksDB flush_job.cc 的先同步目录再发布顺序。twentyeighth-red 两块恢复先同步了两次，另一个注入重用了已停库实例，改为重新打开后注入。twentyeighth-limit-red 重现第二十三版门禁的 3 与 33，green 3 项、first 55 项通过。原两探针分别 2.4492 和 2.4096 秒，均校验点查和重开。独立三份全文为 171 / 39 / 1 / 0、156 / 38 / 1 / 0、39 / 144 / 1 / 0，insert_ignore 同第二十七版，delete 和 delete_workspace 同第二十五版。以上三版 inventory、fmt、Clippy、普通构建与驱动均退出 0，独立原件分别计分。第二十八版完整门禁从 batch28/resume-gate.sh 用冻结归档启动，tree-check.log 667 项，未与宿主普通构建拼接。

第二十九批 twentyninth-red 重现 1235 / 0A000。batch29 的 inventory 退出 2，schema 引用 fulltext 形成循环。改回 schema 负责重复列校验后 batch29b 清单 `d0ecff4572757a40878f7b2360208b510f647395ca71ab969dbd8360f90c34c8`，inventory、fmt、Clippy 退出 0，twentyninth-b-first 全文 23 项通过。

第二十九版修订普通 SHA-256 `721071976c64aab5590bd89298f8ad25a9e36a33cdc62e50118e63f0689017e0`，普通补丁 `fb298206b87340835e2e14c328cd9be0c478568a444cba02ba7bc8914bac70db`。batch29b/ordinary.sh 驱动 0，twentyninth-b-fulltext、fulltext_bm25 各退出 1，177 / 33 / 1 / 0、162 / 32 / 1 / 0，各多匹配 6 条。batch29b/full.sh 启动正式全量，独立核算。

第三十版 batch30 清单 `6b68d8a013be84609d19919ebdc26c29fa9e79d51b4aaae35e05d5708e142ce4`，普通 `a222b0653a6fd1083978409376413e46de45145d4a3eb936d3f9aac6d94478de`，普通补丁 `5ca2eee8426d9d37e2c456f4fa06467e6d4b3ea98cbddefff3437bc89784c7b7`。thirtieth-red 未到批量故障点，first 10 项通过。参照固定 MO scanner.go 的 STRING 规则。第二十八版双引号 200 万行耗时 6.0022 秒，2013 断连。batch30/profile.py 同形 thirtieth-quoted-profile 为 2.3032 秒，点查与重开正确。inventory、fmt、Clippy、构建和驱动均 0。独立 fulltext、fulltext_bm25、gojieba、table_func_generate_series 分别 175 / 34 / 2 / 0、160 / 33 / 2 / 0、42 / 142 / 0 / 0、56 / 0 / 0 / 0，退出 1、1、1、0。前两份写入恢复后建索引超预算，新增四条查询超时。

第三十一版 batch31 清单 `f42de912bca6ddad0b9a1b9ba484b7fc079a7341346905c81d87b84ed2ef7b92`。thirtyfirst-red 在多列 JSON 建索引处报 1235，first 24 项和 lib 2 项通过，含跨列短语、NULL、更新、删除、回滚、重开及嵌套二进制长度。inventory、fmt、Clippy 均 0。

### 第二十九版修订正式全量

[总表](twentyninth-b-full-summary.json) · [逐域](twentyninth-b-full-domains.tsv) · [逐件](twentyninth-b-full-files.tsv) · [对第十九版](twentyninth-b-full-against-nineteenth-full-delta.tsv) · [不可比域](twentyninth-b-full-against-nineteenth-full-missing.tsv) · [对基点](twentyninth-b-full-against-main-658c5d12-delta.tsv)

第二十九版修订正式全量退出 1。72 域通过 / 失败 / 阻塞 5 / 63 / 4。1009 份文件通过 / 失败 / 仅异常 / 未报告 / 上游忽略 / 无语句 226 / 616 / 25 / 134 / 7 / 1。语句匹配 / 差异 / 异常 / 忽略 56117 / 19830 / 5804 / 599，日志含 32 条套接字超时。与第十九版相比，875 份可比，整份通过无增减，新增 37 条匹配，丢失 3 条。恢复 fulltext.sql 第 450 行。ddl/alter.sql 第 301 行字符串主键拼接写入超时，后续会话找不到表，303、304、306 行退化。回放前后输入一致，冻结普通 SHA-256 为 721071976c64aab5590bd89298f8ad25a9e36a33cdc62e50118e63f0689017e0。按本页复现命令，标签 twentyninth-b-full，jobs 1，90 秒域限时，6000 毫秒 socket，UTC 和 REPEATABLE-READ。四个阻塞域 134 份未报告，退出 143。对基点 644 份可比，新增整份通过 14，失去 0。上游整份跳过 6，另 1 份全忽略和 1 份无语句。原始证据在 target/mo-regression/twentyninth-b-full 及同名前缀的域目录。

第三十一版普通 7934eaede6ad7477354d7b42530d5a8f8459764b9bf5ec53e3e4c17a28169448，普通补丁 74adddad0f74c8de038bb28151e23ebf9d3af5b3e5a67533da6ca8aa6230429f，驱动 0，两份全文单跑退出 1，183 / 26 / 2 / 0 与 168 / 25 / 2 / 0。各恢复 8 条原生 JSON 匹配。

第三十二版修订 batch32b 清单 41c940c91c4a0fca316eed59059f51754f4e71e8d63ccaf1b621dca630c186fb，普通 6e4a567b506f9d7d5b960952e293e696a4fde1c699107bebe7d72bcbf42a79cc，普通补丁 b8bc4c1156afc1d41000ae4ba4d5fcd8aaf5d24b4b16ee5dd4e7e19a7507c07f。参考 DuckDB settings.hpp 的 index_scan_max_count 和 index_scan_percentage。原 for_each_row_by_key 对整数主键逐个解码冷块，thirtieth-dense 的 473 个采样中 472 个落在该路径，6.0023 秒断连。现 fulltext_rows 用有界目录估算，满足批量和比例条件时复用集合扫描，继续复验可见性和行数。thirtysecond-red 观察 8192 次点查，first 两项 56.11 秒。修订后覆盖写事务，thirtysecond-b-first 两项 1.12 秒，ft 24 项通过。相同 batch32/profile.py 的 30001 行匹配计数为 30001，0.1802 秒。inventory、fmt、Clippy、普通和驱动均 0。两份单跑 185 / 26 / 0 / 0 与 170 / 25 / 0 / 0，各退出 1。

第三十三版 batch33 清单 48a49bdcb03a559644b8bd2b86fa2313138c145656dd4a62805f8681571c2ce9，thirtythird-red 在合法文本建索引时返回 1235。修订后 lib 5 项、second 25 项通过，涵盖行存与列存、无效文档、语句原子性、回滚和重开。inventory、fmt、Clippy 均退出 0。

第三十三版普通 b6a118649f7a61a9643b83278adee4a9233e4650ca15135c0c294fb9f5902a3e，补丁 589a2ebfe76ca4690cfb96b851081771fb4bf119d62155b33e654d9cd0fe89a6。驱动退出 0。fulltext、fulltext_bm25 单跑均退出 1，205 / 6 / 0 / 0、190 / 5 / 0 / 0。各新增匹配 20 条。

### 第三十四版定向与普通构建

batch34 清单 07c91a0c251d5b172192b800fc444ebb4ccd649f5b3376701f0882e78a0ee202，普通 c7899a3a47a7b6b561b6262891e7a798408bb9fb5ef4217c0ff6ee903fd92207，普通补丁 33aed770ab046e05ed2c1aea37e0074f7748c983365c1fbad5f32933b0936a03。参考固定 MO pkg/sql/plan/function/func_builtin.go 的 CONCAT。thirtyfourth-red 未进入发布点，first 的 column_insert_select 11 项通过，连接 3 项失败。twentyeighth-gate/check.log 同三项失败，940 通过、45 忽略，check、gates 均退出 2，未进强杀。准备 12000 行时曾提前封块，使宽行落在覆盖层。改用事务准备原布局后 thirtyfourth-join 5 项通过。inventory、fmt、Clippy、普通构建及驱动均 0。Linux thirtyfourth-gate 在独立 /work 校验 667 项后开始 check。

target/sql-goal/batch34/ordinary.log 及 target/mo-regression/thirtyfourth-* 单跑 alter 225 / 73 / 0 / 42，group 22 / 23 / 1 / 0，均退出 1。table_func_generate_series 56 / 0 / 0 / 0 退出 0。第 301、311 行匹配，303、313 回填超预算，304、314 连锁。batch34/profile.py 使用同一 BIGINT 合成输入，第三十一版和第三十四版插入 10 万行 2.0541 → 0.2300 秒、删除 0.6287 → 3.6583 秒、追加 2.0910 → 1.9541 秒、计数 1.3160 → 0.5560 秒，重开均为 190000。冷块删除变慢，单次诊断不作性能结论。

### 第三十五版正式回放

第三十五版普通 388657390acc73e259072641f05d82d28587c387140f7ccbaa438136f1c60caf 正式 thirtyfifth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条报告内 56193 匹配、19760 差异、5798 异常、599 忽略。比第二十九版修订 875 份可比，整份无增减，新增 78 条匹配、失去 2 条。ddl/alter.sql 303、304、306 恢复，fulltext.sql 380 与 fulltext_bm25.sql 377 回填退化。 域日志有 28 条 socket 超时。dml、optimistic、optimizer、pessimistic_transaction 各 49、22、21、42 份无报告。ddl 上游跳过 6 份，function/func_datetime_todate.test 全忽略，function/udf.sql 无语句。较 main 可比 644 份，新增 14 份，无整份丢失，新增匹配 10691、失去 2。

[汇总与身份](thirtyfifth-full-summary.json) · [逐域](thirtyfifth-full-domains.tsv) · [逐件](thirtyfifth-full-files.tsv) · [对第二十九版修订](thirtyfifth-full-against-twentyninth-b-full-delta.tsv) · [不可比域](thirtyfifth-full-against-twentyninth-b-full-missing.tsv) · [对 main](thirtyfifth-full-against-main-658c5d12-delta.tsv) · [不可比域](thirtyfifth-full-against-main-658c5d12-missing.tsv)

target/sql-goal/batch35 清单 3be131ed441c60ab9585d18bfb1af7d8ad250584a1a7af65b55ebc8f00016942，普通补丁 cd7acdebde7b7a9eae3a70e1dc0437349462b664a89c1f39367081ad57d5d5f3。batch35/full.sh 执行 python3 scripts/mo_regression_suite.py --mo-source "$MO_SOURCE" --label thirtyfifth-full --jobs 1 --timeout 90 --transaction-isolation REPEATABLE-READ。输入前后、冻结二进制核对一致，外层退出 1。原始 target/mo-regression/thirtyfifth-full 及逐域目录。参照固定 MO buildUniqueIndexTable 与 SQLite 等价唯一键合并。thirtyfifth-red 复现，first 编译失败已修，second 3 过，third 5+34+12 过、2 忽略，fault 1 过。50 万行同键回填由预算拒绝变为 0.0005 秒，旧程序拒绝新目录，重开查重、删除索引和行数正确。alter 229/69/0/42、alter_add_unique_index 25/3/0/0、create_index 99/4/0/0 退出 1，index_metadata 89/0/0/0 退出 0。

### 第三十六与三十七版定向

batch36 清单 e2d62b7b63c8bc9bf33c2b8c187aa3e6723e7ecd53dca482d0c86a5b04c29aac，普通 a16848bb9abe9c60b7b316a26f48434f4893d50de49aa5b09c5cc533bf31b7ee，普通补丁 d8b783413bf151c4214c4c701a1b9ba35664bb60abe7c88ddb9ab8f51f9f931f。参照固定 MO preinsertunique.go 与 index_util.go。thirtysixth-red 未命中发布，first 1 过、index 6+5+6+34+10 过、1 忽略。not_null_check 46/13/0/0、alter 229/69/0/42、create_index 99/4/0/0、secondary_index_insert 63/4/0/0 各退出 1，thirtysixth-dml 90.3959 秒超时退出 1，无 summary。

batch37 清单 acf4a84f64002e80a853bb781080551324cf5397a93eb2fddb548906fd0ad941，普通 122edfc28bee645a3e98fcce685f35c8eb79e509629b11e807f6737ecc1fdb16，普通补丁 51ebde4304f98c83aec20bd2d8fde2c8d0c16a0adeafbb80c6b3baead9dd3f51。thirtyseventh-red 64 行重复解码 64 次，first 2 过、second 8 过。batch36/delete.py 同口径 10 万行删除 33334 行，第三十五版 6.0012 秒错误 2013，507/511 采样在逐键定位。第三十七版 1.0359 秒，重开与即时计数均 66666，退出 0。group 26/20/0/0 较第三十四版多 4 条匹配、少 1 异常，not_null_check 45/13/1/0 第 30 行 6000 毫秒超时，均退出 1。table_func_generate_series 56/0/0/0 退出 0。三版各自 inventory、fmt、Clippy、普通构建、驱动均 0。第三十四版 check 内核 948 过、45 忽略，余项待核。

### 第三十四版独立门禁终态

target/sql-goal/thirtyfourth-gate/{check,restore,normal,gates}.exit 均 0。make check 内核 948 过、45 忽略，集成及 Go race、vet 通过。make restore-wire-crash 28 项均恢复并再次还原。make build 后 before-crash.sha256 与 normal.sha256 完全相同。Linux mors aa2abcc24a5b0dc40a451d271077758bccaafeae06d8457089f1020158bfe4a4，静态库 2711df0fef4197749b5810ea0e2ffaa5b6176cad170e43a4c5bbb99169a76ee5。独立 /work release 包配置 codegen-units=16，不能替代当前正式候选的门禁。

### 第三十八版及修订

batch38 初版清单 41b6c1a3a62dc16cfd58d19cee2b72659ae2b90502b9436a5303c4b5033cab79，普通 8d8f23a391aced0e8a5c36be49a56aff820bf8b577c7496bc6560c672e0d7aea，补丁 4870e64a427692d69d33796c3505f68786e4a338b868edc6da090a60915b13de。thirtyeighth-red 12000 行旧表示 36001 键，压缩后 4 键。first 两会话依次写遇到既有表锁等待，改测同键冲突和提交后写入，second 2 项过。fault 暴露列存未设测试检查点，补齐。inventory 退出 2，去括号处理移回 query 消除依赖环。普通构建与驱动 0，bigtext 因旧读者错误文本断言不符退出 1，旧程序实际拒绝未知 fulltextrun。

batch38b 修订清单 e28945da826a495c86ab6d62915d97b0563b87206f0a3b4c91a2d4b3c449eaba，普通 12dff95e8e3fc84a03bfd2614f074a0bd1891ddf7ec6e3c850f146e78d8247f2，补丁 6136743c3aba9c4a75cfbc653aaa4cd196e9a3a13f78133b9056fad9bf0d7d78。thirtyeighth-b-fault 两组过，third 27 过，inventory、fmt、Clippy、普通、驱动均 0。batch38b/big.py 同口径 3840001 行，第三十七版回填 1037，修订版写入 3.4597 秒、回填 0.4647 秒、计数 0.0022 秒，旧读者退出 1，重开更新一行后 3840000，探针退出 0。两版各自单跑 fulltext 207/4/0/0、fulltext_bm25 192/3/0/0、fulltext1 58/7/0/0、fulltext2 200/21/0/3，均退出 1。对第三十五版前两份各恢复建索引和计数，后两份计数未变。无正式替换。

### 第三十九版定向

batch39 清单 43fbe39491fab7ab7287bcc50849dca8ea59c0c80fa7c02298d45fb4eba54300。batch39/double.py 的第三十七版 4194304 行事务追加 6.0013 秒错误 2013，profile.py 带采样 5.6243 秒，删除 1024 行 1.3641 秒，回滚重开 4194304 行。transaction.sample 的 861 个样本中 692 个在 execute_persistent_write，包含 100 个逐行 JSON 解码。thirtyninth-before 在保存点后首次升级原生事务受限，first 第二次自追加行数断言已按实际输入修正。second 1、third 18、neighbors 6 通过。inventory、fmt、Clippy 退出 0。thirtyninth-gate 从校验 667 项的独立 /work 开始。

### 第三十九版普通构建

普通 efdf3d6d9bdb21dce4e1706a7eee689c6a32b9bb833933714e98db0cbee8dc2c，补丁 b2f05e04ac5b34be12fb06be488db24addef44b296bba039e8b4023b3ef33d8b，构建前后清单一致。batch39/ordinary、驱动与 thirtyninth-double 退出 0，事务追加 4194304 行 2.1436 秒，删除 1024 行 1.4046 秒，私有 8387584，回滚重开 4194304。delete.test 326/0/0/22 退出 0，delete_workspace.sql 16/3/0/0、not_null_check.sql 46/13/0/0 和 group.test 26/20/0/0 均退出 1。正式副本 cmp 一致，thirtyninth-full-018 全文 773/191/0/3。

### 第四十版

batch40 清单 b40c114cd368968eeebe3c455ed82ce62b4b0a82f9b28b98911d6e3fe92ac21b，普通 c34474a4888d67b84067d32442df457b4e82dfb0790c4afb24780a512fea2160，补丁 38ed432b9587bb37d2652d0f51e5088ca101e6358ab4b6d9616d223d5fb35ab6。fortieth-red 复现 1235，second 共 7 项，neighbors 共 50 项，parameters 1 项。fmt、Clippy、inventory、普通构建、驱动退出 0。fortieth-cte 单跑 13/0/0/0 退出 0。union 49/1/0/0、fulltext 208/3/0/0、fulltext_bm25 192/3/0/0 退出 1。对照第三十九版全文域 fulltext.sql 第 447 行恢复。UNION 单跑只剩第 54 行标题差异。详见 target/mo-regression/fortieth-*/error.txt。

### 第四十一版定向

batch41 清单 4a016f164b0f3496985375fec5eb5929a875cf338cd1537371d4a7efed78913a。fortyfirst-first 验证重复键回读、主动中止、后台失败和取消，second 共 25 项，crash 两组含进程强杀，fmt、Clippy 和 inventory 均退出 0。对照基线 twentyeighth-ignore-profile 的 200 万行 2.4096 秒，复验沿用 batch27/profile.py。未改超时与块预算。

### 第三十九版全量

第三十九版正式 thirtyninth-full 退出 1。72 域中 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条中 56196 匹配、19757 差异、5798 异常、599 忽略。输入前后校验、冻结二进制 cmp 一致。166 份无比较，25 条 socket 超时。DDL 整份跳过 6，function/func_datetime_todate.test 全忽略 61 条，function/udf.sql 无语句。与 main 可比 644 份，整份 +14/-0，匹配 +10692/-0。与第三十五版可比 875 份，整份 +0/-0，匹配 +4/-1。两份全文恢复 4 条，window/window.sql 第 1134 行读超时。逐域、逐件和差分见本目录 thirtyninth-full-*，复现入口 target/sql-goal/batch39/full.sh。

### 第四十一至四十四版定向

batch41 清单 4a016f164b0f3496985375fec5eb5929a875cf338cd1537371d4a7efed78913a，普通 1ba35f98bd5c077ebc032cbc2b079e7941b4ab756826b0a2711ca1290e9651ee，含新增文件的补丁 15f812eceecf605d8d5e3674ef819e73cbcb5e152e8402e5ff8404d32c75268e。batch27/profile.py 的 200 万行 IGNORE 用时 1.1547 秒，旧键与重开正确。单跑 insert_ignore 41/3/0/14，not_null_check 46/13/0/0，group 26/20/0/0，均退出 1。第一份仅余 61–63 行分区表差异。

batch42 清单 b63a52a6cbc2910951dff58c1e9228a4f219ada9a81081a21729c7f20b837d04，普通 9aac27eb62ccc7dd15279e028b9b8b364aeb672abd3df5f4ce65b98d4e959bf3，含新增文件的补丁 572006e5664bce08f2fa118e003d05269ad7db10f222c4365ddb257f4580725a。fortysecond-first、second 共 1+13 项过，含进程恢复。200 万行同口径 1.4079 秒，重开正确。单跑 insert_ignore 39/4/1/14，第 76 行读超时，77 行连锁。另两份同第四十一版。

batch43 清单 c223755a75f1db00c218843ef6b4dbd5e18a0485546806b270511b75034100d9，普通 13ba85f009c761eaa8fa878fda0d9823d1d2f37ff929dba6f7c6a7363be1f135，含新增文件的补丁 0dd6c99e7ad104bb5fd0e2a251de2a8ada972bb60f8e477193075f71213181df。fortythird-first 缺少 Row 导入，修正后 second、third 共 1+28 项过、1 忽略。batch43/run.sh 同口径 200 万行私有追加，第四十一版 1.5423 秒，第四十三版 1.0236 秒。后者删除 1001 行用 1.4798 秒，私有剩余 1998999，外部和回滚重开均为 0。delete_workspace 16/3/0/0、insert_ignore 39/4/1/14，均退出 1。以上三版各自 fmt、Clippy、inventory、普通构建和驱动退出 0。

第四十四版 fortyfourth-first 标量与批处理对照 1 项，second 六组 45 过、2 忽略，fmt、Clippy、inventory 均为 0。比较基线 thirtyninth-add 在 5242880 行追加时 6.0004 秒读超时。仅用于诊断，不计正式通过。

### 第四十四至四十六版

batch44 清单 d1ade6a3bc0fbca9c24c9dbd0e1a76e7ba5af706894d65a46d811b4a8d2827e7，普通 547d45b88a6eca427f50321e6de74f7fdf0ebc039f22ef62b5a0cc85d7794d19，含新增文件的补丁 a504f3c5b6e4326c68409600e5d60dfd333c6e0f65a37d563db9e6ca92c4e178。普通与驱动退出 0。fortyfourth-private-2000000 追加 0.8833 秒，删除 1001 行 0.3415 秒，私有剩余 1998999，外部与回滚重开均为 0。fortyfourth-add 在 5242880 行用时 4.3182 秒，10485760 行读超时退出 1。单跑 window 764/302/1/3，第 1134 行匹配，1135 行超时。delete_workspace 16/3/0/0、insert_ignore 39/4/1/14。三份均退出 1。

batch45 清单 1267f94130429b1daddd8cafd9ad45d14fa9da6b4e80a42e7b11fb4dd8439b98，普通 b68d75a0c576d5c2479bbbb61a63a85b6c2b335325c59c0bcf7fc8bf02013347，含新增文件的补丁 64f91960c3c2568ced21227e547c64efaa16dd79412a4750732042e31b126308。清单与 /candidate3 一致。fortyfifth-first 预留耗尽、重开与故障通过，second 共 31 项，crash 两组，fmt、Clippy、inventory、普通构建、驱动均 0。fortyfifth-ignore-profile 200 万行用时 1.2438 秒，旧键和重开正确。fortyfifth-add 自追加 5242880 行用时 5.0798 秒，10485760 行超时退出 1。window、delete_workspace、insert_ignore 单跑同第四十四版，not_null_check 46/13/0/0 退出 1。单跑均不计正式通过。

batch46 清单 87fb232c79d4cb106bb8dbe28d5febc2502db42772269bf153931031a8749618。fortysixth-red 原执行路径拒绝 EXCEPT，first 通过，second 4+8 项，budget 1 项，near 3+59+14 项通过、1 忽略。依据 pkg/sql/plan/utils.go:996–1013、query_builder.go:2396 及 colexec/intersectall、minus。

### 第三十九版独立门禁及第四十四版全量

target/sql-goal/thirtyninth-gate 下 check、restore、normal、gates 退出均为 0。强杀 28 个子场景通过，before-crash.sha256 与 normal.sha256 一致。Linux 普通 1e18f5db0b7b0246ce2040c0467644bc4ffb6eac7b43803414e727f583b9c88a，静态库 0ab3dc6c0049b080001b6a1a1112c8ddc9298775e477c6e90d1d8a27a69fb816。独立 /work 的内核 release codegen-units=16，不与宿主普通全量合算。

第四十四版正式 fortyfourth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份中 226 过、616 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条中 56222 匹配、19731 差异、5798 异常、599 忽略。复现 target/sql-goal/batch44/full.sh，输入前后和二进制核验通过。逐域、逐件、忽略与差分见 fortyfourth-full-*。25 条读超时，166 份无比较。比 main 可比 644 份，整份 +14/-0，匹配 +10718/-0。比第三十九版可比 875 份，整份 +0/-0，匹配 +28/-2。窗口 1134 恢复，1135 仍超时。订阅库第 53、71 行失去匹配。

### 第四十六至四十八版定向

batch46 清单 87fb232c79d4cb106bb8dbe28d5febc2502db42772269bf153931031a8749618，普通 4c0280c74617d4e8605e06b93f65fae33273600be87f9eaf4f01ea1a216b154a，含新增文件的补丁 4550c15205b3f2bd98148d8ecc5bb315a3dbfd5724ff5f6c8b7372cc5c89d688。fmt、Clippy、inventory、普通和驱动均 0。单跑 restore_simple_read 48/0 退出 0，set_operator 19/2、minus 146/21、union_and_union_all 169/6、union 49/1，均无异常，后四份退出 1。

batch47 清单 4f40d27685bb73f75eb9b8d9bba519e280ee12385bc78d07601b60cf4b69d06a，普通 2ab491ee0b725d7655e1cd6bd9f773e13401d5b950aa95d7239c28f22711b81f，含新增文件的补丁 00a093207b039a8a353d92e9dce6b74b357935b0f4361d3e28a0f33b6d774199。first 1、second 31、crash 2 组、fmt、Clippy、inventory、普通、驱动通过。batch27/profile.py 200 万行 IGNORE 0.9545 秒，旧键与重开正确。batch44/double.py 5242880 行 4.0297 秒，10485760 行 6.0002 秒报 2013。单跑 insert_ignore 41/3/0/14、not_null_check 46/13/0/0、window 764/302/1/3、delete_workspace 16/3/0/0 均退出 1。fortyseventh-add/add.sample 中 634 个样本有 261 个在创建临时文件，163 个在物化源行。

batch48 清单 9cbab81d3c67d35fde22306e838fe504fd0e70e14a33e007c8175201169dc457，普通 d31bf94743af5944adeeaba34dbe9681e58e6667d7838c3d46a20bf0b992f652，含新增文件的补丁 14f8104ae2692b4664c92427516d721d143b8dad686201bdf02eeb5c020e5340。first 在准备时误判历史表语法，修复后 retry 1、second 76 过另 1 忽略。fmt、Clippy、inventory、普通、驱动均 0。restore_simple_read 48/0 退出 0，snapshot_read_3 40/9、nonsys_create_snapshot_without_account 487/69、cluster_level_snapshot_restore_to_sys_account 322/59、restore_dropped_account_with_cluster 202/2，后四份均退出 1，均无异常。以上单跑不计正式结果。

### 第四十八版正式全量

第四十八版正式 fortyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 228 过、614 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56280 匹配、19673 差异、5798 异常、599 忽略。固定普通 d31bf94743af5944adeeaba34dbe9681e58e6667d7838c3d46a20bf0b992f652，复现 target/sql-goal/batch48/full.sh。输入前后与冻结二进制核验通过。逐域、逐件、忽略和差分见 fortyeighth-full-*。22 条读超时，166 份无比较，缺 DML 49、optimistic 22、optimizer 21、pessimistic_transaction 42 份。比 main 可比 644 份，整份 +16/-0，匹配 +10776/-0。比第四十四版可比 875 份，整份 +2/-0，匹配 +58/-0。新增 operator/bag_operator.test 和 snapshot/cluster/restore_simple_read.sql。独立门禁另计。

### 第四十九至五十二版定向

batch49 清单 90a6ee9f2e106227b8513d29b042841a53d34d3d0b63bb995f192be8c12aa97a，普通 82177c816756c63f7eb23836c9b91fa018c217a057d3577c453a702ee5c2325f，含新增文件的补丁 20b43b8415b98a073702813774f6e60ae9268635fdedbf3346f42e271dac7b0d。first 1、second 31 过 1 忽略、types 14 过 3 忽略。fmt、Clippy、inventory、普通与驱动均 0。restore_simple_read 48/0 退出 0。set_operator 19/2、minus 164/3、union_and_union_all 169/6、union 49/1 均退出 1，无异常。minus 比第四十六版单跑多 18 条匹配。

batch50 清单 ba402492cdcb9964cf05e333e86ba240586609a0080cd0ae5801439ce82ae888，普通 0f6c9eb7b9bb9c1db2542f6b4f6c6a8e3b803bb8a9b7f8e93f211c6c680cccff，含新增文件的补丁 70487ac99e4e22c5d53a23fb42b4355c0825f8e01cea9469974b5ee4bcec7013。red 复现生命周期拒绝，first 定位列访问保护，retry 通过。最终 crash 2 项含 8 个子进程，second 25 项，ddl 37 项过 1 忽略，fmt、Clippy、inventory、普通与驱动均 0。单跑 truncate_table_3 38/0、truncate_table_4 39/0、drop_table2 31/0、truncate_table 26/0、prepare_transaction 101/0 退出 0。truncate_table_2 73/18/0/3、restore_dropped_account_with_cluster 202/2/0/0 退出 1。后者第 326、331 行都为 SHOW ACCOUNTS。

batch51 清单 dd1ad6db52b67c60384e27c7819157807088ece23c71e0a74b08e29ad3e797a9，普通 f49b4910877a35f500de5119e89dcc5d3d72d72b7183f813632dc53de52c7318，含新增文件的补丁 577b17a2ae783c62ea12bb05f3a23f7df0dc8d9d0a8ba773a48bf314ea472c6b。first 1、second 13 过 2 忽略。fmt、Clippy、inventory、普通与驱动均 0。单跑 pub_sub 104/20 退出 1，第 53、71 行已匹配。pub_sub1 12/0、truncate_table_3 38/0、restore_simple_read 48/0 退出 0。均无异常。

batch52 的 fiftysecond-first 1 过、second 56 过 4 忽略、pins 56 过，fmt、Clippy、inventory 均 0。按固定 MO frontend/show_account.go、authenticate.go、predefined.go 验证权限、元数据、账号和封存块统计。

### 第五十二版普通与第五十三版定向

batch52 清单 c42d2f74732782456e9b53b3d58cae0501494886843764ab95987b0ca91223a1，普通 f2cbf82f42b8ba0b1967f7a6a18ff152f9f80a77ecfb58d3becb0429586c7c37，含新增文件的补丁 5b423006d81322a90806e46bcbaa956842e776b9a7bb09b08315e39272e3d4de。普通与驱动退出 0。单跑 restore_dropped_account_with_cluster 204/0、with_cluster_2 197/0、to_new 20/0、with_account_sp 34/0 全部退出 0。restore_dropped_account 209/33、tenant/drop_account 9/1、tenant/tenant.test 9/1 退出 1，均无异常。证据 target/sql-goal/batch52/ordinary.log 和 target/mo-regression/fiftysecond-*。

batch53 清单 090dd13748e10a18ad33d1f9d627c486b910f13e47327ff3e08851f21b17043e，普通 fb3bf19a97f4e95ac782463118af2815822db0a9f1a8caf828f38ab3424755ad，含新增文件的补丁 445bd89b718fd0909c2e75e7001d5b4b39211aca14dd4fbbb424f9274a301fd1。fiftythird-red 复现重复标题投影问题。first 1、second 58 项、fmt、Clippy、inventory、普通、驱动均通过。单跑 restore_simple_read 48/0、minus 167/0、truncate_table_3 38/0、restore_dropped_account_with_cluster 204/0 退出 0。set_operator 19/2、union_and_union_all 171/4、union 49/1、pub_sub 104/20 退出 1，均无异常。正式入口 target/sql-goal/batch53/full.sh，未计入前版总分。

### 第五十三版正式全量

第五十三版正式 fiftythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56339 匹配、19614 差异、5798 异常、599 忽略。普通构建及输入前后核验一致，逐域、逐件、忽略及可比差分见 fiftythird-full-*。24 条 socket 超时，166 份无比较。缺 DML 49、optimistic 22、optimizer 21、pessimistic_transaction 42。与 main 可比 644 份，整份 +24/-0，语句 +10835/-0。与第四十八版可比 875 份，整份 +8/-0，语句 +59/-0。新增四份 snapshot/cluster/restore_dropped_account 系列及 prepare/prepare_transaction、table/drop_table2、table/truncate_table_3、table/truncate_table_4。第四十八版独立 Linux check 退出 0，内核单测 957 过 45 忽略。

### 第五十四至五十六版定向

batch54 清单 130c96fd85f7b9c5d2ce4faa825a6e130bfcbada2d6c6d70d3ca7e6f460cc3c6，普通 378c8b7c0a8f116fcd1015e90e9ae09be37845254ac627bde95ef858c5e1ccd7，含新增文件的补丁 c32eec3922d597916f5de24b5bb130ee4349cbca0d2172f240f8e35ed9d9532c。初编译发现文件句柄遮蔽行号参数，修复后 retry 1、crash 2、second 32 过。fmt、Clippy、inventory、普通和驱动均 0。200 万 IGNORE 1.264 秒，5242880 行自追加 4.2203 秒，10485760 行 6.0001 秒报 2013。对照第四十七版 0.9545、4.0297、6.0002 秒，未见加速。单跑 insert_ignore 39/4/1/14、not_null_check 46/13、window 764/302/1/3、delete_workspace 16/3，均退出 1。

batch55 清单 91cf95e8717719f20d823a14925e9cf6b08e67f39bffb7bcc18bc2604f17ef74，普通 818fe386d0ffeee2e5b42bc815341dc37b3c4d5275c6b9c80c7715138c6a852f，含新增文件的补丁 d7e1d80bea3d95403f3b8ed3412cab5aa24b286df9547a5855109f4de9180079。red 复现未进入批量发布，first 1、crash 1 含 8 个子进程、second 26 过。fmt、Clippy、inventory、普通和驱动均 0。batch55/index.py 双连接 20 万行普通索引插入，第五十三版 5.0306 秒，本版 0.727 秒。点查、计数、重开和更新校验过。单跑 not_null_check 46/13、insert_ignore 41/3/0/14 退出 1，truncate_table_3 38/0、restore_dropped_account_with_cluster 204/0 退出 0。

batch56 清单 2d58e7eecb982db2be63c91fdee9c12fb7d4ff651a5fb0a11270910afcfe8b0a，普通 4c4dcfbf3921c7c0dd604e4e29d6977fbfaba433196df1acf8b732f766811d8f，含新增文件的补丁 e06e474119b70ceaf610d437ac5ef72743e8761124b751360fac4b5576582b0e。red 复现未进入混合索引批量发布，first 1、second 27 过。fmt、Clippy、inventory、普通和驱动均 0。batch56/index.py 双连接 10 万行普通与唯一索引插入，第五十五版 2.7883 秒，本版 0.922 秒，重开、唯一冲突及更新通过。单跑 not_null_check 46/13、optimizer/index.test 93/35/1/0 均退出 1。上述单次探针并行后台负载不同，不作稳定性能承诺。

### 第四十八版门禁补记及第五十七至五十九版定向

fortyeighth-gate/check、restore、normal、gates 退出 0，内核 957 过 45 忽略，强杀 28 子场景过。before-crash.sha256 与 normal.sha256 一致，Linux mors 2c36c820d679ea717fb0dcb56ed61533786c9a72a5aa8990799941a09aa31bd9，libmors_bridge.a 05307e2cc5d7b774341f74b5d88e67430b6b245cefc71063b1c697b59cfd16b4。独立 Linux 使用内核 release codegen-units=16。

batch57 清单 bfaa22c68d7395d3c6648bfc781142ddcfea865891c3a156ba63ea1601fe1bc8，普通 b49ed99c757cf82fd1f4aadb8f3074609261592339428b3b5974604537c4e990，含新增文件的补丁 b752952ee36bde4e2db224b6983f0d51870aa3be0b993800a833a4967fbdf5db。first 1、crash 2 含 11 个子进程、second 40 项通过。200 万行 IGNORE 1.0005 秒，5242880 行自追加 3.9245 秒，10485760 行 6.0013 秒 2013。单跑 insert_ignore 41/3/0/14、not_null_check 46/13、window 764/302/1/3、delete_workspace 16/3 均退出 1。

batch58 清单 0a10e1a4f4868a66245097ed38977fc03ff7703cdd87e48686a31c9356846c5d，普通 5a155439e485e44ae781da71b4e72db0012e0b9c3ee9902a350c997ad55fc03f，含新增文件的补丁 9f378e16839b6d2958503077ba88fde1658c9d6ca87e27dc96774b61e3550e3e。旧路径 8 片段读 136 次。初次 inventory 检出依赖环，见 batch58/pre-fix。移动解码后 retry 1、recheck 35 过另 1 忽略，recheck 下 fmt、Clippy 和主目录 inventory 退出 0。batch58/replace.py 819200 行第二次 REPLACE 第五十五版 6.0023 秒 2013，第五十八版 0.4634 秒，第三次 0.393 秒，内部 172197 行，外部与回滚后 0。单跑 replace_workspace 19 和 restore_dropped_account_with_cluster 204 全过，另外三份同第五十七版。全量另记。

batch59 清单 3df35c0262a7dc62554ff66d4a21b432bf563f2fc0405847a1ceb877ea7a66e6，普通 dead06a89ff2a7b7b4c9fab051a9c5d491da2ca6376e06f6c379246cbf7d7092，含新增文件的补丁 6d0a0af9ba97c40915a947bfb56b6cf2608311f4c6a74af559b2d7f4601ef392。first 1、second 25 过另 1 忽略。batch59/flushed.py 对 15 万行表先刷盘，50001 个候选键的查询第五十六版 3.4905 秒，第五十九版 0.4215 秒，核对前十行和稀疏键。单跑 index.test 98/31/0/0 退出 1，replace_workspace 19、fulltext_pushdown 14、fulltext_membership 22 全过。batch61/composite.py 双索引写复现 1037。以上三版各自 inventory、格式、Clippy、普通构建和真实驱动均退出 0，时间只代表当次样本。

### 第五十八版正式与第六十至六十三版定向

第五十八版正式 fiftyeighth-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 236 过、606 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56340 匹配、19614 差异、5797 异常、599 忽略。输入前后及普通副本比对一致。逐域、逐文件、差分见本目录 fiftyeighth-full-*。比第五十三版可比 875 份整份 +0/-0，语句 +1/-0（ddl/delete.sql 第 29 行）。比 main 可比 644 份整份 +24/-0、语句 +10836/-0。166 份无比较、23 条读超时。命令见 target/sql-goal/batch58/full.sh。以下证据分版记录，单跑按匹配、差异、异常、忽略排列。

batch60 清单 88807c337d49d6aabcccb3e05138ec9012fd15da06ae426b50da108c30c7bddb，普通 27cae4fc87ffa71467181917fdba99418460b1da346ed8991ceb6595f9140893，含新增文件的补丁 0c1093b5f06349c2516fc4fb42daea41d54fc3f30010fc84fe0ceee3ca270574。first 3、second 67 过另 2 忽略。单跑 union_and_union_all 175、minus 167、bag_operator 52、restore_simple_read 48 全过，set_operator 19/2、union 49/1。

batch61 清单 c9c18a115b836d47410e0affa2de7164f492d9d992f11463eba0cb0bcc7319f2，普通 eb90b833297c90a86f1e71f558b9f9db34d28124c0bdc2c8f17586ffcb1b6ee9，含新增文件的补丁 35f7942a6dde824fe152adf04bd10dec3692cf9bd515506d128d0784c41d7ecf。first 1、second 28、crash 2 过。batch61/composite.py 10 万行复合主键双索引第五十九版 1037，本版 0.936 秒，核对唯一键、隔离、回滚及重开。单跑 index.test 105/21/3/0，not_null_check 46/13，replace_workspace 19、restore_simple_read 48 全过。batch64/delete.py 15 万行全删 3.8267 秒报 1037，短表名同负载 6.0013 秒报 2013。

batch62 清单 01fd9b35aa6b553d0d66ab468556067ce0a72ce61016d7972e7107e3d6b83c05，普通 1510ad7162a594630b95c004cb3eb34167ad2176730a46ff6e163d7cb9f9087f，含新增文件的补丁 36bad4d4ed067b2b9e37f0991d2cb4025033c552f31c13cec407c271d5ea0a33。first 1、second 34 过。batch62/ignore.py 10 万行表间复制第五十九版 5.0995 秒，本版 2.5568 秒。单跑 insert_ignore 39/4/1/14、not_null_check 46/13、replace_workspace 19 全过、index.test 105/21/3/0。

batch63 清单 41e3eaf31313b91b107a4b02b54678f23f8795460040bb2da99d705be5db7e18，普通 539a0da28f11a3d1314ae239af29880f0f4fa6c90055c2c5538f2fa31e96c279，含新增文件的补丁 5f67da259cbcdd2f5ddbf1704775a34fe5d35f9d28dc258b641350422b28e861。first 2、second 30 过。单跑 set_operator 21、union_and_union_all 175 全过，system_variables 87/88、system_variables_new 45/95。四版各自 fmt、Clippy、inventory、普通及真实驱动退出 0。第六十三版正式另记。

### 第六十四版定向

batch64 清单 1df083a06222e45a62a373097047cc6eb564add49074cb05127036e3ebd7b6c5，普通 adbb9449536555dca3d205dce755ee5a0f28b1349c4e1639f5d79bf0b4cbbe9c，含新增文件的补丁 d09c02f90d521d7e63851a62dc61835a9001e9024b4636e3e4e5c532036962b5。red、first、visible、trace 各 101，跟踪确认可重复读通过 write_with_policy 取得排他锁。locked 1 过、crash 5 过。recheck 4 过 1 失败，故意损坏索引后存储层已停服，修正夹具恢复与重开顺序。reopen 2、second 20、atomic 1 过，含全删清索引后、提交前、提交后故障与强杀。fmt、Clippy、inventory（655 文件）、普通、驱动退出 0。

batch64/delete.py 同负载删除从第六十一版 1037 改为 1.014 秒影响 150000 行，检查另一连接、重用唯一键、重开。普通单跑 index.test 113/16/0/0 相比第六十一版第 96、97、99、101、110、111、120、121 行恢复匹配，无丢失。insert_ignore 41/3/0/14，replace_workspace 19、restore_dropped_account_with_cluster 204、restore_simple_read 48 全过。第六十三版正式及第六十五版独立计分。

### 第五十八版门禁、第六十三版全量及第六十五版定向

target/sql-goal/fiftyeighth-gate 的 make check（内核 962 过、45 忽略）、make restore-wire-crash（28 个子项）、make build 及总退出码均 0。强杀前后普通服务 4178ffb57f5256717a6d3e3b34c8c318e97df70174f6eafcfd0497bed03d0808，静态库 0408c0617a2802ae31b2e71668ed5eb1a8c3e11a86c667c85fc1a82ad5d9f551。独立 Linux arm64 3 CPU、6 GiB，release codegen-units=16，不能替代最终默认配置验收。

第六十三版正式 sixtythird-full 退出 1。72 域 5 过、63 失败、4 超时。1009 份 237 过、605 差异、25 仅异常、134 未报告、7 上游忽略、1 无语句。82350 条 56348 匹配、19606 差异、5797 异常、599 忽略。输入前后与副本一致，命令 target/sql-goal/batch63/full.sh，逐域、逐件、差分见 sixtythird-full-*。比第五十八版 875 份整份 +1/-0，语句 +8/-0，set_operator 26、27 行恢复且整份通过，两份 system_variables 分别恢复 4、2 条。比 main 可比 644 份整份 +25/-0，语句 +10844/-0。25 条读超时。上游 6 份跳过、1 份全忽略、1 份无语句见 summary.json。

batch65 清单 2727f4e051382ccc7b650d918cb9e5deacd51716734deac984ee2e0068004430，普通 369cc720fc4d9f2a663780dbc83680d5e2f018725e2355880424f05f61a8bcb5，含新增文件的补丁 2cf052f220ac5e6e815ffac8e32de4c29c4eb358340031e0fd1b7ccd13fa263f。red 101，first 2、second 51 过，fmt、inventory（655 文件）、普通及驱动退出 0。Clippy 101，grouped_object_overlap_and_failed_sync_leave_no_publication 显式 drop 非 Drop 类型，未进入正式。batch65/series.py 同口径第六十三版 5.9885 秒，本版 2.4904 秒插入 9999996 行，检查旧键、总数与重开。单跑 insert_ignore 41/3/0/14，index.test 113/16/0/0，replace_workspace 19、restore_simple_read 48 全过。

### 第六十六和六十七版定向

batch66 清单 ee5a8c99a0bc0f647839ca6592b4398a940aa9b8cb0a27e631a211aab8d0efaa，普通 78b3e73b6ac26ad2c63183b47fb5cdaa24fa6bab6d5af2a367b1c95a9ff0f40d，含新增文件的补丁 a65492b33331698085159825cd6accd2a7ac2a127d11f6e9666befd8e0783d58。red 101，3 项控制屏障断言失败。first 3 过、1 子进程入口忽略，second 1 过，wire 真实客户端文本与预编译通过。insert_ignore 41/3/0/14，index.test 116/13/0/0，第 14、16、67 行恢复，replace_workspace 19、restore_simple_read 48 全过。sixtysixth-gate/check 编译中主动中断退出 2，后续验证切换到第六十七版。

batch67 清单 91fa9c314d90e4c1ae369e450684497f9f0f9180d36a836991ed9c5702aa95db，普通 017c982fefd27cdf58bf3fdfd5cf1bc0ec4d45ed60fc3c693210db634572e869，含新增文件的补丁 18c38b0b0300e7531c962ea8f8ab361e814ec88f702c5ec492c0e56d32c66a84。red 101，原先拒绝条件视图。first 6、second 15 过。case_when 117/3、func_coalesce_1 69/1、view 80/21、index.test 118/11、restore_simple_read 48/0，均无异常及忽略。index.test 较第六十六版第 69、70 行恢复，无丢失。两版各自 fmt、Clippy、inventory（655 文件）、普通及真实驱动均退出 0。上述为定向结果，完整回放单独记录。

### 阶段集成的验证边界

第六十六版正式回放写出 32 个域记录后人工停止，套件退出 143，缺少 files.json，统计脚本退出 1。不计入全量结果。第六十七版为本次集成源码，普通构建及上述定向测试已有记录，sixtyseventh-gate/check 在编译中人工停止，退出 2。未执行该版恢复强杀及后续普通重建，也未开始该版全量。最近一次完整回放仍为第六十三版。未完成全套兼容验收。
