# 固定 MO 回放编排：macOS arm64 受控证据

## 身份与复核边界

- 实施工作树 `work/mo-parity-8ca86e09` 基线 `36af55c0bb1504a5043765ad9bea36bb5b1f012d`；普通制品回放对照 SHA-256 `11adf666aed47f95b42e10ca414eec8cc0d283c9d252eb63f24f3d2f62fba57c` 内嵌 Go VCS 修订 `578cc73ba5ad256fc29afe32b12bf6fe4cd28594`。历史原报告与该字节一致，实际产品修订以制品内嵌身份和重新构建为准。该报告保留为编排前后对照。
- 原 SQL/预期来自 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。case 树 `6b3e662f8ed275edbcc0bff18ea924510312e665`，resource 树 `995af3b05f07e5c8d7d3c94a93ae94450178eec6`。比较由 tester `309a0ca650e0c55e90292767fd61e4976818d66d` 运行；既有补丁 SHA-256 `7de6d54e64cfcde1f8181bf1d054facbf5e8c3dfe1efdc9fe2d0a218edf87812`，编译类和 JAR SHA-256 `59dd596e085da34b264c4bcc6d10e1a5eafc3765d71624bdb72497c428108fc3`，严格列元数据及系统库清理自检通过。MO 对照 `mo-service` SHA-256 `a7db832a267d8c2965887913591965344bf3adb6ac06a2112c5c0b79b7dce0e9`。
- 每域独立空库与 JVM，环回临时端口、`REPEATABLE-READ`、UTC、禁用 LOCAL 上传、JDBC 读超时 6 秒、域预算 90 秒、并行 2。输入、预期、资源、tester 和比较标准保持固定。
- 原始输出位于实施树 `target/mo-regression/<label>/`。全套目录保留 `summary.json`、`domains.json`、`files.json`、`inventory.json` 和普通制品；领域目录保留 `summary.json`、`tester.log`、`server.log` 以及 tester 实际写出的报告。子报告和 suite 拷贝逐项一致，1,009 对输入逐项校验。

| 标签（实际退出） | 冻结差异 SHA-256 | 全套摘要 SHA-256 |
| --- | --- | --- |
| `batch1-progress` (1) | `e2835f81ed558f174cfd2fd1684fba8bfe3d77a0276748f4d980c6cefc86fd53` | `a2448b4d749248cd85543ccec139a8f335a34809b93b24d3b264b0525bff205a` |
| `batch2-combined` (1) | `71d12ae4b4328f67f0e420ae5912cac0f2d16c670c45325a305c04e62307253a` | `4c21befdb6b851ef768b41632382d31c5d839154afb8b1bf68e1179daa4b0f2a` |
| `batch3-zero-statement` (1) | `a8159a6f7257fba92853b67c3e8702c05ce1ba825397ddb01004a3e86930daa6` | `ee646f4ecc12bf135a20c3c5bd1e39db339c8ebb43e64b86db42919ca6ade6cd` |

`batch1-progress` 的差异包含当时的账本与变更记录；后两轮只冻结 runner 与测试差异。库存 SHA-256 为 `1f8a0da8dcec5e0b0d7865d5257bcba8e9177e0e0fca7cb104c58c7f81a4a4ed`。第三轮的 `function` 域仍超时，`function/udf.sql` 保持 `unexecuted`；两次独立复跑的 `no_statements` 没有填入正式全套。最新 Python 全量 112 项及定向 25 项均退出 0。

## 反例与实际复验

| 行为 | 固定参考及修前 | 历史普通制品受控复验 |
| --- | --- | --- |
| 领域超时报告 | 固定 tester `Tester.java::executeRunMethod` 在整域结束才写报告；`Executor.java::run` 更早记录逐文件事件。历史 DML/optimizer 的 49/21 份正式报告都缺失，日志分别有 2/5 个完成记录。 | `batch1-progress-012/031` 分别保留 2/11 个诊断，正式状态仍 `blocked` 且未报告 49/21。`batch1-original-checkpoint-1/2` 重复得到 30 匹配、2 差异、2 忽略。两次真实 TCP `mysql` 读回 `3,16,-2,11`。 |
| 悲观域系统会话 | `base-fixed-mo-fixture` 原快照 83/83，`base-snapshot-default` 13 匹配、70 异常；历史域连接失败后 tester 进入不可恢复状态。 | `batch2-combined-032` 清除该连接故障，按原顺序留下 18 个完成事件。快照 71 匹配、12 差异、0 异常；`batch3-snapshot-guard` 的正式原文件计数相同。两个独立 `mors serve` 中 `sys:dump` 经 TCP MySQL 写入，`dump` 重连同样读回 `COUNT=3,SUM=16,MIN=-2,MAX=11`；错误密码和未配置的 `sys:root` 分别返回 1045/28000、1449/HY000。后续 `ddl_atomicity.sql` 耗尽 90 秒，领域仍阻塞。 |
| 无可执行语句 | `fixed-mo-comment-only` 与 `batch3-comment-only-before`：`function/udf.sql` 在固定 MO 和 `mors` 上 tester 均退出 0，原报告及完成日志均为零，旧 runner 判未执行。 | `batch3-empty-1/2` 都列为 `no_statements`，没有未执行文件；由于零条有效比较，单文件仍退出 1。`batch3-metadata-guard` 34/34，退出 0。定向回归覆盖非空范围、漏报告、带 tester 标签、可执行特殊注释、重复/截断日志、截断原报告及全零范围。 |

`function/udf.sql` SHA-256：`0d79d412413eb7266b4695b923ba54dbe84bed192f8d31d874f45e5a7e69b4fd`；其原 `.result`：`bfbf33245cdde9e3702dec1552d04ea1e3fafcf74c9b4ecf8cef5b4e62ab1cf7`；孤立 `function/func_args_length.result`：`6cbf87ae4bf2fa4e3dbdf6ab1721da515868f5c8346cca839f6a1898c0945809`，其同名 SQL/test 不存在。三份原件保留；UDF 和参数长度行为须另验。日志完成计数和零语句文件均不增加正式 SQL 比较数。

## 当前主干的普通制品

`target/mo-regression/current-release-build/` 冻结未修改产品源码的普通 `mors`，SHA-256 `abe85d383ad25ddc0a5a97c9b6f3b3f30fe9ab2b1b5718c4aed3c6875a0def2c`。本机 Go 自动探测将嵌套链接工作树的 `.git` 文件略过，走到外层仓库并嵌入 `578cc73b…`。该次构建另存 `current-release-auto-vcs/`。重建时显式绑定实施树的 `GIT_DIR` 和 `GIT_WORK_TREE`；`go version -m` 实测内嵌 `36af55c0bb1504a5043765ad9bea36bb5b1f012d` 和 `vcs.modified=true`。目录内 `source-identity.txt` 记录未修改的产品源码边界及原生归档，`runner.patch` 冻结编排差异。

| 同一普通制品的正式回放 | 退出 / 匹配 / 差异 / 忽略 / 异常 | 超时（无正式报告文件数 / 完成日志诊断数） | 无有效比较 |
| --- | --- | --- | --- |
| `current-runner-before`，基线 runner | 1 / 42,910 / 17,246 / 1,078 / 29,458 | `dml` 49/0，`optimizer` 21/0 | 304 |
| `current-runner-after`，修后 runner | 1 / 42,552 / 16,964 / 695 / 25,251 | `dml` 49/7，`optimizer` 21/5，`pessimistic_transaction` 42/18 | 308 |

逐字节对照两轮 `mors`，分别审计 72 个子报告、1,009 对原文件和配置；`current-runner-after/identity-audit.txt` 保留逐项审计结论。前、后 `summary.json` 的 SHA-256 分别为 `90f8fbcb31571a376c1b86e112d2c4bea3458868c99010613d7f960a9b3138ef` 和 `5180c841da62af004d8672cbd30084e329288bd622e47426495534f5c7a66dee`。悲观事务域修后越过登录阻塞，在 `ddl_atomicity.sql` 达到域预算。整域超时影响正式计数，完成日志没有回填。

修后 `function` 域耗时 77.526 秒，正式报告完整，但固定 tester 在 `Tester.java:183–192` 写完报告后以成功率 73% 退出 1。`current-runner-after-019/{report.txt,tester.log}` 对 `function/udf.sql` 都记录完整零语句，旧规则仍标未执行。对同一原始输入和日志复跑分类反例由失败转通过：要求文件齐全、计数守恒、原报告和文件完成日志一致，退出 1 时另外核对固定 tester 正常生成报告和末尾的失败阈值日志；套件也从原始证据重验。该域正式结果保持失败、10,779 匹配 / 3,893 差异 / 225 忽略 / 1 异常。测试覆盖未知退出、截断、不完整或重复报告及失败后的分类；编排定向 26 项、全 Python 113 项通过。

| 使用同一普通件的回放 | 实际退出与正式匹配 / 差异 / 忽略 / 异常 |
| --- | --- |
| `current-empty-1/2` | 两次退出 1；完整零语句分类，仅 `function/udf.sql`，无未执行项。 |
| `current-metadata` | 退出 0；34 / 0 / 0 / 0。 |
| `current-dml-checkpoint` | 退出 1；30 / 2 / 2 / 0。 |
| `current-snapshot-default` / `current-snapshot-fixture` | 均退出 1；默认 13 / 0 / 0 / 70，固定 `dump` 测试身份 71 / 12 / 0 / 0。 |
| `current-opt-group` | 退出 1；19 / 25 / 0 / 2；原文件第 13 行首次超过 JDBC 6 秒。 |
| `current-dml-delete` | 退出 1；原文件第 183 行首次超过 JDBC 6 秒，90 秒达到外层预算，缺正式报告。 |
| `current-ddl-atomicity` | 退出 1；73 / 22 / 0 / 2，首差 `enable_fault_injection()` 未实现；`fixed-mo-ddl-atomicity` 为 97 / 0 / 0 / 0。 |

同制品两次 `mors serve` 独立启动，真实 TCP `mysql` 写读 `COUNT=3, SUM=16, MIN=-2, MAX=11`，并验证错误密码和未配置身份的拒绝。所有定向回放保留同一严格列元数据设置。

## 共享热行读取的普通候选

`target/mo-regression/hot-dedup-release/` 的普通 `mors` SHA-256 为 `b5d3ca6f934e41943a6144357a0c6f62a3efee40e28b1aec5411a156e74667a0`，VCS `36af55c0bb1504a5043765ad9bea36bb5b1f012d`、`vcs.modified=true`。`sha256.txt`、`build.exit`、`build.log`、`go-build-info.txt`、`source.patch` 保留构建输入与结果。`integrated-source.patch` 冻结二进制不变时最新 runner 和测试，摘要 `485bf95f9838ba821f7e01a5afbecfb492d9d308230d2b975979b67d59799895`。先前与旧门禁重叠的构建记录单列，当前候选由串行普通重建取证。

`wire.jsonl` 两次通过真实 TCP MySQL 读回和认证拒绝。`hot-dedup-wire-{1,2}.*` 两次通过真实 MySQL 的过滤结果、事务回滚和诊断：修前 `(候选载荷字节, 二次交付字节, 热行数)=(408,408,8)`，修后均为 `(408,0,8)`。实际 RocksDB 定向测试覆盖旧视图、删除、更新、不启用热索引的路径和提前停读。未改变持久格式。

`budget.jsonl` 保留真客户端执行官方 SQL 片段：`optimizer/group.test` 第 13/16/17/19 行分别为 3.366/3.388/3.415/2.900 秒；`dml/delete/delete.test` 第 183/184 行仍为 6.011/9.144 秒。DML 的 `524288,2147745792,1,8192` 聚合结果与显式事务回滚后的读回一致。片段时间用于定位热点。相同 SHA 的官方原文件和守护如下；所有结果保留严格列元数据。

| 原文件证据标签 | 退出 / 匹配 / 差异 / 忽略 / 异常 | 正式报告与首差 |
| --- | --- | --- |
| `hot-dedup-metadata` | 0 / 34 / 0 / 0 / 0 | 守护通过。 |
| `hot-dedup-udf` | 1 / 0 / 0 / 0 / 0 | `no_statements` 分类成立；零比较文件单跑保持阻塞。 |
| `hot-dedup-opt-group` | 1 / 26 / 20 / 0 / 0 | 51.675 秒完成，首差由第 13 行 JDBC 超时移至第 21 行 `CLUSTER BY`。 |
| `hot-dedup-dml-delete` | 1 / 300 / 18 / 22 / 8 | 85.013 秒完成，首次 JDBC 超时仍为第 183 行。 |

`fixed-mo-cluster-wire.jsonl` 与 `mors-cluster-wire.jsonl` 确认 `CLUSTER BY` 是独立的持久表定义差异。固定 MO 的 `SHOW CREATE` 保留单列和复合列顺序，重复值及 NULL 可插入并正确分组；已有主键和临时表返回 20105，未知列返回 20301；当前候选对这些建表语句返回 1064。源锚点为 `pkg/sql/plan/build_ddl.go:1563–1602`。

`fixed-mo-transactions-wire.jsonl` 保留固定 MO 双会话对照：显式事务中新建无主键表和插入可读，其他会话提交前不可见，回滚后仍不可见；`autocommit=0` 的 SQL PREPARE/EXECUTE 建表在 COMMIT 后可见。禁外键检查仅作用于设置会话；禁用时孤儿写入和删父表成功，父表缺失期间 `SHOW CREATE` 隐藏外键且恢复检查后仍可写入；同名父表重建后关系再次可见，新孤儿写入返回 20101。冻结 `mors` 的同驱动结果另列 `mors-transactions-wire.jsonl`。

`hot-dedup-runner-suite` 正式退出 1，逐字节核对 `mors` 后审计 72 个子报告、1,009 对原件。正式计数 31,771 匹配 / 13,073 差异 / 470 忽略 / 25,250 异常，537 份无正式比较。`dml`、`function`、`optimizer`、`pessimistic_transaction` 依次在 `insert_duplicate.sql`、`table_func_generate_series.test`、`group.test`、`ddl_atomicity.sql` 截止，保留 10、224、5、18 份完整诊断，四域均缺正式报告。`function/udf.sql` 在该轮保持未执行；定向或单域补跑独立保留。`summary.json` SHA-256 `2bee3cc3f6debcb9f95a5e1a8af078e02d9318aafe1845f79e68ec70244ba7a1`，其余摘要见 `identity-audit.txt`。全套运行期间仅补了 Rust 的 `#[cfg(test)]` 诊断断言，产品二进制和 runner 源未变。与 `current-runner-after` 比较，有 96 份先前通过的文件因本轮函数域超时失去正式覆盖，其余先前通过文件均保持通过。`previously-passed-differences.json` 和 `previously-passed-function-serial.json` 留有逐文件对账；96 份均在同制品独立函数域具备非空比较、零差异及零异常，套件记录保持原样。

同制品、相同 90 秒预算的 `hot-dedup-function-serial` 单域完整回放退出 1，83.265 秒读完 231 份官方 case，10,700 匹配 / 3,809 差异 / 225 忽略 / 164 异常。`function/udf.sql` 正式单列为 `no_statements`，另外 4 份异常文件保持未执行。这个原始报告补出了套件重验反例：完整报告里的已知异常与已证明的零语句应并存。`aggregate-audit.txt` 记录修后套件用原文件、日志及报告通过重验，仍保留领域失败与四份未执行。

第一次 `make check` 在 Rust 库测试中 924 通过、2 失败、5 忽略。扫描诊断原断言要求二次读取，并把回退假定为固定字节数；已改为按真实扫描事件对账，定向 `scan-diagnostic-tests-v2.exit` 为 0。二进制 ALTER 强杀测试在 15 秒内未产出 `alter_rows_written` 检查点，失败子进程日志为空；保留原断言，隔离重跑 `binary-alter-recovery.exit` 为 0。完整串行 `make check` 实际退出 0：Rust 1,995 通过、0 失败、60 忽略，普通重建逐字节等于 `b5d3ca6f…`，Go race、vet、版本、Clippy 和恢复特性编译通过。外层末尾的源码逐字节检查退出 1；`check-serial-audit.txt` 和 `serial-source-audit.patch` 拆出运行中变化的两个 Python 文件及之后加入的下一批 Rust 测试断言。最终 Python 113 项单独通过（`python-final.log`），产品源码在该轮门禁中保持不变。

## 暂存写集合版本索引

原始证据目录 `target/mo-regression/column-publish-plan/`。同驱动、双环回连接和同合成输入在固定 MO `a7db832a…` 与修前普通制品 `b5d3ca6f…` 均通过：提交前另一连接读零行，提交、回滚后的聚合为 `8999,40504578,2,9001`，复合主键返回 `(10,99),(9001,1)`。修前普通制品重开后仍一致。`fixed-mo-wire.jsonl`、`mors-before-wire.jsonl` 保存原步和制品摘要。

`red-test.patch` 只改真实 SQL `COMMIT` 的读取断言。`red.exit=101`，六份私有碎片在旧发布路径读 24 次，目标为 12 次；旧路径为判定净变化、实际发布各做一次两遍合并。修后共享同一份预算内的版本索引，碎片验证和最终版本解码沿原路径，普通事务与 RESTORE 沿用各自现有提交边界，持久格式不变。相同回归 `green.exit=0`，逐行比对 25,000 行；另有净空水位、坏碎片、保存点、取消、成对强杀、重开及 RESTORE 定向守护通过。`large-spill.exit=0` 另验超过 65,536 行的真实 SQL 溢写。前一制品 DML 域到期时位于 `dml/insert/insert_duplicate.sql`；固定 MO 单独回放该原件（`publish-plan-fixed-mo-duplicate`）为 570/570，4.559 秒、严格元数据、退出 0。
冻结普通制品 SHA-256 `ecb8c8a7ff9a5c41325dd5825254048317a1999385059b5fcef6af85d9360336`；基线 `36af55c0bb1504a5043765ad9bea36bb5b1f012d`、`vcs.modified=true`，源码差异 SHA-256 `cea0927bae3eb12c5c8c8e01a1ebd2bad2b3b8614f53c2278c45d2e677751ed5`。普通构建退出 0。两次独立实例的 `mors-wire-{1,2}.exit` 均为 0，事务中另一连接读零行，提交、回滚、重开后读回 `8999,40504578,2,9001` 及键值 `(10,99),(9001,1)`；两次提交耗时为 0.178 / 0.179 秒。固定 MO 和前候选在同输入上各有一次观测，分别为 0.063 / 0.206 秒；这些观测只用于定位。

| 同制品官方原件 | runner 退出 / 匹配 / 差异 / 忽略 / 异常 | 首差和覆盖 |
| --- | --- | --- |
| `publish-plan-dml-delete` | 1 / 303 / 15 / 22 / 8 | 85.592 秒，首差从第 183 行移到第 184 行 JDBC 超时。固定 MO 326 / 0 / 22 / 0；同输入诊断的 183 / 184 行耗时为 4.185 / 8.267 秒，读回 `524288,2147745792,1,8192`。 |
| `publish-plan-dml-duplicate` | 1 / 427 / 143 / 0 / 0 | 5.308 秒完成 570 条，首差第 31 行 SET 内标量子查询报 1235。固定 MO 单文件 570 / 0 / 0 / 0。 |
| `publish-plan-opt-group` | 1 / 26 / 20 / 0 / 0 | 37.811 秒；首差仍为第 21 行 `CLUSTER BY`，与前候选匹配、差异条数一致。固定 MO 46 / 0 / 0 / 0。 |
| `publish-plan-metadata` | 0 / 34 / 0 / 0 / 0 | 严格元数据守护通过。 |

`publish-plan-suite` 正式套件退出 1，`status=failed`；72 域、1,009 对原件及严格元数据身份已复核。正式结果为 42,554 匹配、16,963 差异、695 忽略、25,250 异常，308 份无正式比较。DML、optimizer、悲观事务分别在 `delete_workspace.sql`、`index.test`、`ddl_atomicity.sql` 达到领域时限；各有 49 / 21 / 42 份无正式报告、6 / 7 / 18 份完整日志诊断。`function` 在 64.361 秒生成正式报告，`udf.sql` 独立列为无语句。与上一热行候选相比，新增正式比较的 229 份文件全部在 `function` 域，其中恢复 96 份通过文件；没有丢失已比较或已通过文件。与本树初始同编排候选相比，比较文件集合和通过文件集合均无变化；三个域的超时仍阻止放行。`identity-audit.txt`、`comparison-audit.txt` 保留报告摘要、文件对账及未回填检查。

同一普通制品的串行 `make check` 退出 0（`column-publish-plan/check.{log,exit}`）：Python 113 项，Rust 1,996 通过、0 失败、60 忽略，Go race、vet、格式、Clippy、恢复特性编译和版本检查通过。门禁重建的普通 `mors` 与冻结件逐字节一致，构建输入与 `source.patch` 一致。`make restore-wire-crash` 退出 0，表、库、账号、集群四种恢复范围各过四个检查点（`restore-wire-crash.{log,exit}`）。随后普通 `make build` 退出 0，重新逐字节等于冻结件，构建输入一致（`post-restore-build.{log,exit}`）。此处验证进程强杀恢复。

DML 大批量写入时限与 `SET` 的求值是独立问题。固定 MO 的 `doSetVar` 经 `pkg/frontend/util.go:195–245` 在同一会话构造查询；`target/mo-regression/set-scalar-subquery/{mo,mors}-boundary.jsonl` 显示单列、空集、多行错误及拒绝读表的行为。固定 MO 还取多列首值，并在 `BEGIN; UPDATE; SET @v=(SELECT …)` 后让另一连接立刻读到新值，随后 `ROLLBACK` 保留该更新；该事务边界作为独立安全项处理。

## DML 与 optimizer 的共同发布热点

`target/mo-regression/column-publish-plan/budget-phase-{sample,late}.jsonl` 使用同一普通 `ecb8c8a7…`、相同临时表前置和真实 `mysql` 客户端。正式原件回放与采样分开保留。早窗 `group.test:13` 为 4.775 秒，栈进入列存提交发布；第 17 行为 3.953 秒、`COUNT(*)=290000`，栈进入聚合。`delete.test:183/184` 早窗为 4.952/10.125 秒。第 184 行早窗采到 `insert_select::materialize` 和热行候选扫描，晚窗 `budget-phase-late/delete/line-184.sample` 则有 1,426 个 `commit_sql_write` 和 1,420 个 `apply_cancellable_sql_column_rows` 栈样本，进一步进入 `commit_row_with_head`。晚窗第 183/184 行为 4.711/10.134 秒；第二连接在写入及回滚后均读回 `524288,2147745792,1,8192`，探针退出 0。诊断使用宽读取时限和进程采样，耗时不作为原件、领域或发布性能通过证据。

发布路径在事务持有发布边界期间，逐行重取同一张表的 token 锁、版本和热索引 marker。下一反例在真实 SQL `COMMIT` 中计数；每行锁、旧块前像、主键、marker 有效性、取消/回滚及同步持久性仍沿用当前规则。独立的扫描、聚合和领域时限继续跟踪。

## SET 与普通查询共用会话读取

固定参考 `f964de9b…`，`pkg/frontend/mysql_cmd_executor.go:871–878` → `pkg/frontend/util.go:195–245`，用会话查询求值。`target/mo-regression/set-scalar-subquery/` 保存固定 MO 与旧普通制品 `ecb8c8a7…` 的真实客户端对照、Rust 红灯、源码和测试差异。旧候选在 SET 子查询返回 1235。新路径共用查询 AST 校验、会话视图、角色规则、逐表授权和子查询执行；保留多项赋值失败时的原值及已有变量转换。

新普通制品 SHA-256 `1d21258fc6664baf96f6e12af7b28bb1d33ad2bdd4d4cc88490136f6a9d4030c`；源码差异 SHA-256 `25553a883b5949e4a6f3835755d1a126a2d241fd421dc6a205ef952ebd4c2147`；基线 `36af55c0bb1504a5043765ad9bea36bb5b1f012d`，`vcs.modified=true`。普通构建、格式、`make inventory` 均退出 0；Rust 定向 20 通过、0 失败、1 忽略（缺历史 v73 reader）。`client-boundary-{1,2}`、`client-authorize-{1,2}`、`client-aggregate-{1,2}` 六次独立实例均退出 0。两次提交、回滚、重开后精确读回 `8999,40504578,2,9001` 和复合键 `(10,99),(9001,1)`。两连接验证 SET 读己之写、外部保持旧值、回滚可撤销；空集 NULL、多行 20101、拒绝读取后变量不变。角色规则启用时 SELECT 和 SET 同样只读允许行；关闭角色改写和权限缓存后，撤权使两条路径返回相同错误。三个系统变量读回 `80`、`90`、`STRICT_TRANS_TABLES`。

| 同件官方输入 | 改前匹配 / 差异 | 改后匹配 / 差异 | 观察 |
| --- | --- | --- | --- |
| `dml/insert/insert_duplicate.sql` | 427 / 143 | 447 / 123 | 20 条 SET 恢复；首差第 31 → 32 行，索引目录不返回物理索引表名，后续 PREPARE 收到 NULL。固定 MO 570/570。 |
| `sequence/seq_func2.sql` | 33 / 42 | 38 / 37 | 单列、多行拒绝和聚合相关新增匹配；变量名及多列语义差异仍存在。 |
| 两份向量索引目录原件 | 53 / 7、9 / 10 | 55 / 5、11 / 8 | 各新增两条 SET 匹配；索引内部表与控制命令仍有差异。 |
| `metadata`、角色、SET、PREPARE 守护 | 34/0、136/0、7/9、95/6 | 34/0、136/0、7/9、95/6 | 成功与失败断言集合均保持。 |

`official-scopes.tsv`、`official-audit.txt` 覆盖 31 个选定范围，核对固定原文件/预期摘要、MO、tester、严格元数据、隔离、时区和制品身份。共 1,780 匹配、645 差异、1 忽略、0 异常，2 个范围通过、29 个仍有差异，零漏报、基础设施错误和超时。`prior-guard-assertion-delta.json` 保存 8 个有对照范围的失败行差异；原始成功 SQL 多重集无减少项。首次客户端因探针未导入仓库模块而未启动；首次原件命令在 Git 身份预检失败。修正环境后使用同一冻结件取得上述结果。同一冻结件的 `make check` 实际退出 0（`check.{log,exit}`）：Python 113 项，Rust 2,000 通过、0 失败、60 忽略，Go race、vet、格式、Clippy、恢复特性编译和版本检查通过；普通制品和有效源码分别与冻结件、`source.patch` 相符。同件的正式套件 `set-scalar-suite` 退出 1（`set-scalar-subquery/set-scalar-suite.exit`），5 域通过、64 差异、3 超时；`identity-audit.txt` 核对 72 域、1,009 对原件和严格元数据，且 DML、optimizer、悲观事务域的 49/21/42 份缺正式比较与 6/7/20 份诊断记录分开保留。末尾原件分别为 `delete_workspace.sql`、`index.test`、`dedupjoin.test`。正式合计 42,604 匹配、16,915 差异、695 忽略、25,248 异常、308 份无比较。与 `publish-plan-suite` 比，25 份文件的匹配合计增加 50，差异减少 48、异常减少 2，已比较和已通过文件集合均相同。DML 隔离原件新增的匹配没有填入全套。

候选保留单列规则、角色过滤、非锁定读取及事务回滚。固定 MO 取多列首值，观察到 SET 绕过读投影的角色过滤，并允许所测的嵌套锁、CTE 及隐式提交。这些行为单列缺口，隐式提交待批准。目录、内部索引表和 PREPARE 保持独立验收。

## 同表行发布复用元数据

固定 MO 与候选共用客户端事务探针。普通候选 SHA-256 `194a3577f30a5990718377f84faf8682b3d748dee6627e45c3cce15056a0b737`，有效源码差异 `f2356414258e0938e7bc1725b707643fc2568b29f3155cf9acc530e082d65dbc`。`target/mo-regression/column-publish-metadata/` 保留真实 25,000 行 SQL `COMMIT` 红绿：表级 token、版本、marker 读取计数从 `[25000,25000,25000]` 降为 `[1,1,1]`。布局测试核对跨表及租户切换、坏 marker 回滚和原有读快照；普通和 RESTORE 行发布复用同一实现。两次独立客户端均退出 0，依次验证外部读零行、提交后及重开 `8999,40504578,2,9001`、主键返回 `(10,99),(9001,1)`，回滚保持前次提交结果。

同件 `official-audit.txt`：`delete.test` 从 303/15/22/8 变为 303/16/22/7（匹配/差异/忽略/异常），首个 JDBC 超时仍在第 184 行；`group.test` 26/20，首差还是第 21 行；`insert_duplicate.sql` 447/123；`prepare_transaction.sql` 95/6；`metadata` 34/34。`publish-metadata-suite` 退出 1，审计 72 域与 1,009 对原件，正式合计 42,601 匹配、16,916 差异、695 忽略、25,250 异常、308 份无比较。DML、optimizer、悲观事务分别缺 49/21/42 份正式报告，6/7/20 份完整日志另记诊断。`identity-audit.txt` 中汇总 SHA-256 `f37f7d4d61009050d6f4713d657a732e6c7f11b151a3affddf65f8802bd650d0`；未把任何补跑计数合并到正式报告。

相比 `set-scalar-suite`，文件通过与比较覆盖保持不变。减少的三条匹配分别进入 JDBC 超时：`fulltext/fulltext.sql:414`、`function/table_func_metadata_scan.sql:41` 和 `function/table_func_metadata_scan_idx_tb.sql:18`；另有 `git4data/clone/clone_can_rollback.sql:52` 从 JDBC 超时变成语义差异。保留原始域日志，需隔离复验才可判断与发布改动的因果。同件 `check.exit`、`restore-wire-crash.exit` 和 `rebuild-after-restore.exit` 均为 0；`restore-wire-crash.log` 的表、库、账号、集群各四个提交检查点共 16 路全部通过。`complete.txt` 记录普通制品重建后与冻结制品及有效源码差异逐字节核对。签收范围为这次复验覆盖的行发布及进程级恢复。

## 字段列表使用当前库状态

普通制品 SHA-256 `f3f36ec97a9bcca4c180a0d639ab189beeebc12665929b2dd7d1ed45b38b90db`，最终源码与测试差异 `6373296fc8d36e927000c82758e07b0ea8c27174deaede4b711f96ecee1def2a`。`target/mo-regression/wire-field-list-probe/` 保留固定 MO `mo-extended-wire-state.jsonl`、旧候选真实包及红测、两次新普通件 `mors-verified-{1,2}.log`。无库的 `COM_FIELD_LIST` 返回 `1046/HY000`；有库时空字段 EOF，连接在失败切库前后、事务内外及受限角色下仍可按既有授权执行下一条 SQL。代码复用 Rust 当前库状态与 Go 既有协议状态。首次 native race 中测试误用受保护的 `default` 库，保留 `gateway-native.log.first`；改用当前隔离实例自建库之后六项 race 全过，普通制品保持同字节。

`abi-mix.exit` 为 0：新 Go 与旧 15.1 Rust 链接后启动拒绝，`unsupported kernel ABI minor: 1 (requires 15.2)`；旧 Go 与新桥链接后真实 `SELECT` 和 `USE` 成功。`field-list-metadata` 保持 34/34；`field-list-database` 维持 179 匹配、23 差异、1 上游忽略，首差第 13 行。两原件的严格比较无异常或超时。同一冻结普通件的 `check.exit` 为 0，`check.log` 记录 Python 113 项，Rust 2,004 通过、0 失败、60 忽略，Go race、vet、格式、Clippy、恢复特性编译和版本检查均通过。`complete.txt` 记录 `make check` 后的源码和普通制品逐字节审计通过。列目录差异继续单列。

同件正式 `field-list-suite` 退出 1（`wire-field-list-probe/field-list-suite.exit`）。`identity-audit.txt` 核对普通制品字节、固定 tester、严格元数据、72 域和 1,009 对原件；正式合计 42,603 匹配、16,916 差异、695 忽略、25,248 异常，308 份没有有效比较。`dml`、`optimizer`、`pessimistic_transaction` 超时，分别保留 49/21/42 份缺正式报告及 10/7/20 份诊断记录。相对 `publish-metadata-suite`，仅两个元数据扫描原件各恢复一条匹配，已比较与已通过文件集合保持不变；这些读取在隔离对照中两端都成功，未归因为字段命令。正式汇总 SHA-256 为 `685b1d18b62ef3104f20bb39d1e842b42be9e391eca12997fe0265f5f34302e0`。

上一批的计时对照：`target/mo-regression/publish-meta-variance-{fulltext,metadata,metadata-index}-{base,current}/` 中三个正式超时的读取在相同身份和隔离设置的逐文件回放中，两个候选都匹配；`publish-meta-variance-clone-{base,current}` 中克隆故障注入两端均返回成功，固定预期是注入错误。全套计时差与克隆功能缺口分别保留，三条读取的可重复退化因果尚未证实。

## 列存大语句的二级索引写集

原始证据在 `target/mo-regression/large-index-write/`。固定 MO `a7db832a…` 与旧普通件 `f3f36ec9…` 用同一 PyMySQL 输入；`mo-v2.jsonl` 确认 100,000 行单索引和 60,000 行混合索引成功、写者自身可见、另一连接提交前保留旧值、回滚恢复、尾部唯一冲突 1062。`mors-red-v2.jsonl` 记录两种大写入均被旧扫描物化预算拒绝，小索引写入成功。真实列存回归 `red.exit=101`，报 `1037/HY001 secondary index write exceeds local-alpha budget`；`green.exit=0`，索引集成 10/10，列存事务 96 通过、1 忽略，暂存索引锁 7/7，既有索引故障与进程强杀 1/1。

小语句维持内联预检。列存原生事务和可暂存写入的大语句共用原事务内的增量写集：先撤旧键，再校验、增加新键，失败随该语句撤销；索引编码及 RESTORE 准备路径保持原规则。普通制品 SHA-256 `22866deda0ef4633a2b63acf7d275ed3bc1bee3f4fc9be195cdbfae845d9ec69`，源码差异 SHA-256 `827e115b878305aa6f6caa62cda95590c511224f5d17837011cabd2e63bb7de9`，VCS `36af55c0bb1504a5043765ad9bea36bb5b1f012d`。`client-{1,2}.exit` 均为 0；两次独立启动的真客户端均精确验证索引聚合、私有可见性、回滚、冲突及提交后的读回。

| 固定原件 | 修前 / 修后正式计数（匹配 / 差异 / 忽略 / 异常） | 同件逐断言 |
| --- | --- | --- |
| `dml/delete/delete.test` | 303 / 16 / 22 / 7；修后 90 秒到期，缺正式报告 | 修前第 337 行被旧预算拒绝；修后日志最后可见第 254 行 EXPLAIN 差异，第 337 行没有有效的执行或比较证据。 |
| `optimizer/index.test` | 63 / 65 / 0 / 1 → 92 / 36 / 0 / 1 | 成功文本条目 +32 / −3；第 7、8、12 行恢复匹配。第 11 行复合主键表和第 96、110、120 行整表删除触发 `secondary index write set exceeds transaction budget`；前三条删除失去旧件的成功记录，旧件在相关段落拒绝了前面的批量写入。第 14/16 行仍是 FLUSH 精度差异，第 134 行仍遇 JDBC 超时。 |
| `disttae/disttae_filters/ranges_filters/ranges_filters.sql` | 10 / 5 / 0 / 0 → 12 / 3 / 0 / 0 | 第 6 行普通索引写入和第 7 行点读恢复匹配；首差移至第 10 行。 |
| `subquery/subquery-with-in.sql` | 712 / 2 / 21 / 0 → 712 / 1 / 21 / 1 | 第 1122 行十万行写入恢复；第 1123 行在新数据规模下超过 JDBC 6 秒，随后第 1124 行实际 90,001、期望 20。 |
| `metadata` | 34 / 0 / 0 / 0 → 34 / 0 / 0 / 0 | 退出 0。 |

`official-audit.txt` 对照固定 MO、原件摘要、UTC、严格元数据、JDBC 6 秒及 `REPEATABLE-READ`；上述失败原件各自退出 1。`large-index-write-suite` 审计同件 72 域、1,009 对原件，退出 1、`status=failed`：42,612 匹配、16,906 差异、695 忽略、25,249 异常，308 份没有有效比较。`dml` 在 `delete.test`、`optimizer` 在 `index.test`、悲观事务在 `dedupjoin.test` 达到 90 秒，分别缺 49/21/42 份正式文件，同时保留 2/7/20 份日志诊断；`identity-audit.txt` 核对同一制品和输入身份。`large-index-write/formal-previous-delta.json` 对账 1,009 对原件：相对 `field-list-suite`，已比较和已通过的文件集合均不变，5 份正式计数变化。`disttae` 另一个范围原件 `between_filter.sql` 增 6 条匹配；全文和克隆的异常变化分别保留。同件完整 `make check` 退出 0：Python 113 项，Rust 2,005 通过、0 失败、60 忽略，Go race、vet、格式、Clippy、恢复特性编译和版本检查均通过；`restore-wire-crash.exit` 和 `rebuild-after-restore.exit` 均为 0：表、库、账号、集群各四个 RESTORE 检查点共 16 路通过，普通重建结果与冻结制品逐字节相同。

`large-index-write/crash-wire.exit=0`。真实 PyMySQL 使用同一普通制品，在写入 60,000 行并确认写者可见、其他连接不可见后，于 `COMMIT` 前强杀；重开后基表为零行，普通与唯一索引均无该键。在另一次写入收到 `COMMIT` 确认后强杀；重开后基表为 `60000,1,60000,1800030000`，两个索引查回 `(59999,59999)`，重复唯一键返回 1062，基表聚合保持不变。`crash-wire.log` 保存制品身份、时间线和读回；结论限于进程级恢复。

## 同快照的热行点读游标

普通 `target/mo-regression/hot-read-cursors/mors` SHA-256 `2afd088b296083a10a08743dfc19531a5ac1764b182ccd8004302281b277b5b2`，`source.patch` SHA-256 `9e3b9df7c167d6fe54202e2cb173a0327296b6240b604db87521d161e7a6a26a`。`binary-identity.txt` 记录 macOS arm64、基线 `36af55c0bb1504a5043765ad9bea36bb5b1f012d` 和 `vcs.modified=true`。

`red.exit=101`：真实 RocksDB 热扫描 8 行打开 24 个点读迭代器。`green-v2.exit=0`：有 marker 时复用 3 个，旧位置索引回退复用 2 个，缺精确载荷时报告存储故障且预算归零；158 个向量测试、36 个布局测试通过。`green.exit=101` 保留首次绿测的断言错误：服务错误含 `storage failure:` 前缀。持久格式不变。固定 MO 的默认悲观读已提交与显式 SI 分开验证，结果见账本。`after-wire-{1,2}.exit` 均为 0：常规聚合的双连接、回滚、提交与重开结果通过；这两轮没有记录向量热读路由。

| 固定原文件 / 范围 | 真实退出码 | 严格比较及剩余差异 |
| --- | --- | --- |
| `optimizer/group.test` | 1 | 26 匹配、20 差异，首差第 21 行；与旧件相同。 |
| `dml/delete/delete.test` | 1 | 90 秒超时，缺正式报告；与旧件相同。 |
| `function/table_func_metadata_scan.sql` | 1 | 32 匹配、27 差异，与旧件相同。 |
| `metadata` | 0 | 34/34。 |

`official-audit.txt` 核对原件、测试器、严格元数据、隔离和制品身份。`group.test:19` 独立真客户端两轮旧件约 2.89/2.85 秒，当前件约 1.74/1.76 秒，固定 MO 约 0.013 秒。该探针未采集到执行路径的因果证据；旧分页聚合与向量扫描有不同入口。

同一 PyMySQL 的 `vector-mo-v2.exit`、`vector-before-1-v3.exit`、`vector-after-{1,2}-v3.exit` 均为 0。两端有合格行时读取 `30.75`，无合格行读取 NULL，写者读取私有更新 `20.49`，另一连接仍读 `30.75`；回滚保持原值，提交后读 `12.24`。候选两次独立启动和重开均核对成功。服务端日志按同一 query ID 关联已成功的 `decimal_sum`、`route=vector` 和 `hot_rows=4,cold_rows=0`；写者私有工作区走既有路径。双方使用 `DECIMAL` wire 类型码 `0`、标度 `2`。首轮诊断按 `NEWDECIMAL` 断言失败，第二轮候选的日志关联漏掉引号，均保留原始退出码。

同字节的 `hot-cursor-suite` 退出 1：42,610 匹配、16,907 差异、695 忽略、25,250 异常、308 份无正式比较，通过 `identity-audit.txt` 对账 72 域、1,009 对固定原件且无回填。DML、optimizer、悲观事务各缺 49/21/42 个正式文件记录，诊断完成日志为 2/7/20；最后错误日志分别在 `delete.test:254`、`index.test:20`、`dedupjoin.test:9`，只代表已记录位置。与上一轮相同的文件具备正式比较及通过状态；`fulltext.sql:414` 和 `fulltext_bm25.sql:411` 新增 JDBC 超时，`clone_can_rollback.sql` 一条异常转为差异。正式 `summary.json` SHA-256 `145529bb84f5b390c940b5b0de732bc51916057b31cdd70b5f59072174f9ea7b`。这些全套结果保留，因果另验。

同件完整 `make check` 复验 `check-v2.exit=0`，Python 113 项、Rust 2,006 项通过、0 失败、60 条件忽略；格式、Clippy、恢复特性编译、Go race、vet、版本命令均通过。首次 `check.exit=2` 是测试中手动释放无析构的 `Publisher`；用局部作用域修正后 `repro-final.exit=0`。`sha256-v2.txt` 对应最终源码差异 SHA-256 `016ce6ba3e9649bff942a2ffeaddd8c9e6172b5f384cebd33e8cc24912cc196e`，普通重建、冻结和 `hot-cursor-suite` 用件全部经 `cmp` 核对。该批沿用读路径，未另跑 16 路 RESTORE 插桩。

## 普通重名建库的写者准入

`target/mo-regression/duplicate-database-admission/mors` 普通制品 SHA-256 `aafc5cfb30b36a64e3eb179255c2925df05f710b25fdc18e4ab439378697119b`，`source.patch` SHA-256 `013d01bee422df0338a030e5b772c4c6cd3767295e30f796ce48839d1e43f85b`。`binary-identity.txt` 记录基线 `36af55c0bb1504a5043765ad9bea36bb5b1f012d`、`vcs.modified=true`、macOS arm64。固定 MO `pkg/sql/compile/ddl.go:70–109` 在数据库锁前判断重名。候选在 Rust 会话的只读目录准入中先检查身份和 CREATE 权限，再识别当前租户已存在的库；新名仍经过写者准入和锁内重查。显式事务、`IF NOT EXISTS` 和持久格式沿用原路径。见 [ADR 0125](../../docs/adr/0125-read-committed-snapshot-and-writer-wait.md#普通重名建库的写者准入)。

`red.exit=101` 复现 `1205` 对预期 `1007`，`green.exit=0` 同一回归同时核对新库仍受写者准入、持锁事务提交后正常创建及读回。`explicit-ddl.exit=0` 两项通过；`roles.exit=0` 六项通过、一项条件忽略；`inventory.exit=0`。`mo-reference-v5` 与修前 `before-wire` 分别约 0.45 ms 返回 1007、1.001 秒返回 1205。`after-wire-{1,2}.exit=0` 的两个普通入口实例分别约 0.091/0.080 ms 返回 1007；没有 CREATE 权限仍返回 20101，提交后持锁事务的表可读，两个租户可分别拥有同名库。固定 MO 同连接撤权时效、跨租户缺表诊断与候选有独立差异，继续入账。

| 固定原文件 / 范围 | 固定 MO | 修前普通件 | 修后普通件 |
| --- | --- | --- | --- |
| `pessimistic_transaction/atomicity.sql` | 退出 0，210 匹配、12 忽略 | 退出 1，178 匹配、31 差异、12 忽略、1 异常 | 退出 1，179 匹配、31 差异、12 忽略、0 异常；首差第 78 行 |
| `pessimistic_transaction/database_operator.sql` | 退出 0，156/156 | 退出 1，117 匹配、39 差异 | 退出 1，117 匹配、39 差异；首差第 62 行 |
| `metadata` | 原件守护 | 退出 0，34/34 | 退出 0，34/34 |

`official-audit.txt` 对账固定原件、严格元数据、测试器、JDBC 时间约束、隔离及普通制品。`line-audit-v2.txt` 对比逐条成功和错误：`atomicity.sql:130` 从 6,000 ms 无结果恢复为严格成功，原有成功零丢失；`atomicity-window.txt` 核对固定 MO、修前、修后的六句窗口；`database_operator.sql:215` 仍失败，事务内先 DROP 后 CREATE 的原有缺口使其仍返回重名，诊断增加库名；`metadata` 逐条不变。

同字节的正式 `duplicate-db-suite` 退出 1：72 域、1,009 对原件，42,613 匹配、16,905 差异、695 忽略、25,249 异常、308 份无有效比较。`identity-audit.txt` 核对输入和制品；`duplicate-database-admission/formal-previous-delta.json` 记录相对 `hot-cursor-suite` 的逐文件变化，两次的已比较文件和通过文件集合一致。`database/new_database.test:21` 重名诊断转为严格成功；两份全文 COUNT 在这轮转为匹配，旧件的 6 秒超时仍须隔离复现；`git4data/clone/clone_can_rollback.sql:52` 本轮达到 JDBC 6 秒，继续单列。DML、optimizer、悲观事务域缺正式报告的文件分别是 49/21/42，保留 6/7/21 份超时前完成记录，未回填正式计数。最后记录的位置分别是 `delete_workspace.sql:7`、`index.test:20`、`drop_table.sql:7`，用于定位后续执行阶段。

同件 `make check` 退出 0。183 个 Rust 测试制品合计 2,007 通过、0 失败、60 条件忽略；Python 113 项、Go race/vet、Rust 格式及 Clippy、恢复特性编译和普通构建均通过。`duplicate-database-admission/{check-audit.txt,complete.txt,sha256.txt}` 核对冻结产品源码、普通重建及正式套件制品。签收范围限于普通重名写者准入和第 130 行回归窗口。

## 无序列存 DELETE 的有界选行

`target/mo-regression/column-delete-limit/` 保存固定 MO 行为、修前失败和冻结制品。固定 MO `pkg/sql/colexec/limit/limit.go:66–91` 达到上限后停止拉取下游批次。候选复用视图逐行选取，谓词命中够数后停止，随后仍一次性应用删除。近邻有序、二级索引、嵌套读取继续走既有路径。真实内核会话的访问计数由 4,096 降为 33；`green-v2.exit=0`、`adjacent-v2.exit=0`，四个近邻目标共通过 72 项。`reference-wire`、`before-wire`、`after-1-wire`、`after-2-wire` 均退出 0；双连接验证 20,000 行、私有 INSERT、`LIMIT 0/3`、回滚和提交，提交后总数 19,997、谓词匹配 1,815。

冻结普通件 `538c310c22697d06563d4e12ebfc01b36a289a0ede33f56c615798d1b99304a9`；有效源码差异 `4971d5ba3e496927c92e6cb72f83c3bb6c59724d5d679d044f19cf46963e1cf1`。`official-audit.txt` 核对固定输入、比较规则及两代制品。`delete.test` 固定 MO 326 匹配 / 22 忽略，候选前后均超时且缺正式文件报告；两份 `tester.log` 均记录第 184/185/186/188 行的自引用 INSERT、第 198 行 COMMIT、第 215/224 行 COUNT 共七次 JDBC 6 秒超时。第 254 行为最后记录的 `EXPLAIN ANALYZE` 差异。`tail-{reference,candidate}.exit=0` 隔离执行第 237–256 行；第 256 行 DROP 约 26/0.28 ms，随后两端 `SELECT 1` 正常。该窗口未复现 DROP 阻塞，整文件前缀仍需看自引用 INSERT、私有 COUNT、COMMIT 及累积时限。`delete_workspace.sql` 固定 MO 19/19，候选前后均为 10 匹配 / 8 差异 / 1 异常，首差第 7 行的 8,192,000 行事务内 INSERT。`delete_multiple_table.sql` 两代候选和固定 MO 均保持 89 匹配 / 2 忽略，`metadata` 近邻候选保持 34/34。

同字节 `bounded-delete-suite` 退出 1。`identity-audit.txt` 对账 72 域、1,009 对原件；正式为 42,613 匹配、16,906 差异、695 忽略、25,248 异常、308 份无比较。DML、optimizer、悲观事务域分别缺 49/21/42 份正式报告，有 2/7/21 份超时前完成记录，诊断记录单列。`formal-previous-delta.json` 显示与 `duplicate-db-suite` 的有效比较和通过文件集合均相同，克隆原件一条异常转为差异。同件 `make check` 退出 0：Python 113 项；183 个 Rust 测试制品共 2,008 通过、0 失败、60 条件忽略；格式、Clippy、恢复特性编译、普通构建、Go race/vet 和版本查询通过。`complete.txt` 记录本地门禁后普通生成物和有效源码差异均与冻结件逐字一致。本批变更范围为选行，沿用此前验证的发布边界。

下一批先验证既有列存私有暂存能否流式消费独立 INSERT 源；大事务私有读取和发布另验。

## 显式事务中的独立整数序列暂存

证据目录 `target/mo-regression/transaction-series-staging/`。固定 MO `pkg/vm/engine/disttae/txn.go:607–720` 按语句边界转储事务私有输入。固定参考用同一 MySQL 驱动验证迟到赋值失败、其他连接不可见和整事务撤销；候选另验保存点。改前真实 Rust 会话在 `red.log` 收集 48 行源结果；修后 `green-v3.exit=0` 逐行送入原格式的私有缓冲，初次写和失败写均有实际碎片同步。迟到 1690/22001 只撤销失败语句，前序写、保存点及格式 85 保持。三个 Rust 近邻目标 26 项通过，私有溢写 5 项通过 / 1 条件忽略，发布强杀守护 1 项通过。

普通候选 SHA-256 `27513bee30a2f0331e35e07663efad231231ab344b3fc18913bce7b411006458`；有效源码差异 `0f424c3882b7109823da05196ddc9b2cad63923ce4cc7123dfe3c16121ac4849`。`after-{1,2}-wire.exit=0` 两轮验证双连接可见性、迟到错误、保存点、重新提交和重开。`kill-private-wire.exit=0` 对同件验证：12,000 个已确认暂存行在未提交强杀后全部不可见；重试并确认提交，第二次强杀重开读到 12,001 行及首尾值。两次强杀仅针对此次隔离实例。

`official-audit.txt` 记录原件身份和两代候选：`delete_workspace.sql` 两代均为 10 匹配 / 8 差异 / 1 异常，首差第 7 行；`replace_workspace.sql` 两代均为 14 / 4 / 1，首差也是第 7 行；`update_workspace.sql` 45/45、`metadata` 34/34 持平；`table_func_generate_series.test` 54 / 1 / 1，首差第 44 行。候选 `exact-workspace-wire.log` 执行第 7–10 行的 8,192 行窗口：影响 8 行、私有计数 9,184、回滚后 0；同一脚本 8,192,000 行在 6 秒报 2013，其他连接仍见 0。原件时限缺口仍在。独立宽窗口 `sample-exact-workspace-wire.exit=0` 的同件第 7 行在 6.603 秒确认 8,192,000 行，外部及回滚后均为零；两份 `part-*.sample` 记录大量 `stage_independent_series`、`stage_column_row` 和 `column_sync` 栈样本，未进入提交。宽窗口及采样用于归因。

`merge-budget-{ref,candidate}.log` 将 4,300,000 行诊断拆开，使用 120 秒客户端窗口，只用于定位。固定 MO 写入约 1.15 秒，私有 `LIMIT 1` 约 1.69 ms、私有计数及提交后均为 4,300,001。候选写入约 4.94 秒确认，其他连接只见 1 行，私有 `LIMIT 1` 报 `1105 write set merge budget exceeded`；随后查询报实例停服，诊断退出 1，提交阶段未到达。下一批先验证单调追加私有行能否绕过读取的全局版本索引、按扫描需求停止，再独立核对提交预算和写入超时。

同字节正式 `series-staging-suite` 退出 1。`identity-audit.txt` 核对 72 域及 1,009 对固定原件。正式统计为 42,612 匹配、16,905 差异、695 忽略、25,250 异常、308 份无比较。DML、optimizer、悲观事务仍分别缺 49 / 21 / 42 份正式报告，诊断完成 2 / 7 / 21 份。`formal-previous-delta.json` 记录已比较和文件级通过集合均与上一件相同；`fulltext.sql:414` 重新出现 JDBC 6 秒异常，克隆原件一条从差异转异常。同一冻结源码的整仓 `make check` 退出 0；`transaction-series-staging/complete.txt` 记录门禁后比对，`source.patch` 和普通 `bin/mors` 仍分别与冻结补丁、回放制品逐字节一致。条件旧版本读者测试保持忽略。SQL 全套和公开契约暂未签收。

`zero-comparison-audit.json` 逐份核对 308 个零比较状态：112 份因三域超时缺正式报告；188 份在七个已写报告的域中首个异常为 tester 无可用连接；另有 7 份上游忽略、1 份无可执行语句。七域第一处连接失效分为系统 `dump`（DDL、JOIN、乐观事务）、系统 `root`（克隆、租户）以及原例创建或恢复的租户身份（快照、访问控制）。报告附域、原件行和日志行。连接失败及其前置账号行为分别核对；不能把这些异常归给 DML 或 optimizer 的写入超时。上游忽略、无语句与孤立 `.result` 继续独立验收。

### 单调追加的事务私有扫描

`target/mo-regression/private-column-read/`：改前真实 Rust SQL 回归在 `LIMIT 1` 前读了 48 次私有碎片，资源额度反例返回致命 `1105/HY000`。修后首个查询只读一片，COUNT 每片一次，保存点及同身份墓碑回退保持；同一额度反例返回非致命 `1037/HY001`，恢复额度后原事务和其他会话仍可读。故意破坏片段会触发校验错误，重开只能看到已提交空表。记录在 `red-{append,budget}`、`green-{append,budget,spill,overlap,composite,staging,delete-limit}` 的日志和退出码；共 12 项验证通过，1 项条件忽略。

普通冻结件 SHA-256 `d20b5415893aa776b9187610d86eaef061b4fa356da11cad927e3318dc84c593`，`source.patch` SHA-256 `2c215c62da0075280fd06941d3e6e5bc3b60f747e5d894721ace3b8cf78a9189`。`ref-large-wire` 在固定 MO 上读取精确计数 4,300,001、范围 0..4,300,000，另一连接提交前读 1、提交后读 4,300,001。前一普通件在私有 LIMIT 报致命 1105（`transaction-series-staging/merge-budget-candidate.log`）。新件 `after-{1,2}-large-wire` 两轮在 6 秒客户端时限内确认 4,300,000 行暂存，私有 LIMIT 为 0.84 / 0.69 毫秒，COUNT 约 1.00 / 0.98 秒，COUNT 与范围均匹配；其他连接读 1。`COMMIT` 仍报 1105，预检拒绝并未发布，两连接可继续使用，写者能重开事务和回滚。对应小事务真实客户端和强杀后重开也通过。

同件 `private-column-after-workspace` 从 10 匹配 / 8 差异 / 1 异常增至 12 / 6 / 1，首差从第 7 行 INSERT 移至第 9 行私有 COUNT。`exact-workspace-wire-v2` 用原 SQL 取得 8,192,000 行暂存（5.45 秒）和受影响 1,000 行的 DELETE（1.50 秒），COUNT 返回 1037；随后同一连接读回 `SELECT 1`、完成回滚，第二连接全程看到零行。`private-column-after-replace` 保持 14 / 4 / 1，首差是第 7 行 819,200 行 REPLACE 工作区的前置插入超时。`private-column-after-limit` 保持 24 / 2 / 1，首差是第 21 行 800,000 行自动提交插入超时；`private-column-fixed-mo-limit` 为 27/27。`private-column-after-update` 45/45、`private-column-after-metadata` 34/34。`official-audit.txt` 核对原件与同件身份。同件正式 `private-column-scan-suite` 退出 1；四个超时领域及逐文件身份见下节。同件 `private-column-read/check.exit=0`；`check.log` 记录 114 项 Python 测试、183 个 Rust 测试制品共 2,012 通过、0 失败、60 条件忽略，以及 fmt、Clippy、恢复特性编译、普通构建、Go race 和 vet 通过。`complete.txt` 记录门禁后源码补丁与普通制品逐字节一致。下一项分别验证稀疏覆盖的私有读取与大提交的发布成本。

### 系统会话夹具与租户前置差异

`target/mo-regression/zero-comparison-fixtures/scopes.tsv` 记录五份首个会话异常的原件。`zero-fixture-before-*` 与 `zero-fixture-fixture-*` 只改变隔离实例的引导身份，均使用 `27513bee…`；固定参考用 `zero-fixture-fixed-mo-*` 和 `zero-comparison-fixtures/mo-*/client.{out,exit}` 核对原件和真实 MySQL 登录。原件摘要、严格元数据、固定 tester 类/JAR、UTC 与 6 秒客户端时限一致。计数为匹配 / 差异 / 忽略 / 异常：

| 官方原件 | 固定 MO | 默认候选 | 匹配原例系统身份的候选 |
| --- | --- | --- | --- |
| `ddl/create_table_as_select.sql` | 928 / 0 / 30 / 0 | 389 / 325 / 30 / 214 | 533 / 395 / 30 / 0 |
| `git4data/clone/clone_dup.sql` | 12 / 0 / 0 / 0 | 0 / 0 / 0 / 12 | 11 / 1 / 0 / 0 |
| `join/fulljoin_tables.sql` | 174 / 0 / 0 / 0 | 36 / 28 / 0 / 110 | 112 / 62 / 0 / 0 |
| `optimistic/atomicity.sql` | 152 / 7 / 0 / 1 | 69 / 2 / 0 / 89 | 124 / 35 / 0 / 1 |
| `tenant/privilege/alter_user_password.sql` | 70 / 0 / 0 / 0 | 22 / 3 / 0 / 45 | 65 / 5 / 0 / 0 |

`zero-fixture-full-*` 为同一候选的整域诊断，保持原目录和文件顺序。`zero-comparison-fixtures/domain-fixture-delta.json` 对正式 `series-staging-suite` 核对同一原件及二进制哈希：DDL、克隆、JOIN、租户域分别恢复 29、9、8、24 份比较；DDL 保留 6 份上游忽略。`domain-fixture-validation-v2.log` 记录乐观域启用实际会话后触发 90 秒域超时（22 份无正式报告，末尾正在执行 `optimistic/insert.test`）。固定 MO 的 `atomicity.sql:94` 在这套单机配置也触发 6 秒客户端时限，乐观模式要独立验证。租户域还保留 11 份零比较，`tenant/clustertable.sql:3` 因创建账号选项未实现，使第 14 行真正的租户登录失败。正式套件仍使用原夹具；以上诊断不回填正式结果。`system-fixture-wire-v2.log` 用两个真实 MySQL 连接分别验证裸系统名和 `sys:` 限定名可以读写合成库，未知租户仍报 1449。随后在 `d20b5415…` 的正式 `private-column-scan-suite` 启用六域映射；`identity-audit.txt` 核对所有 72 域、1,009 对原件、严格元数据与各域 tester、二进制和身份。原始套件退出 1，46,270 匹配、18,478 差异、599 忽略、17,003 异常，239 份无比较。`formal-previous-delta.json` 逐文件核对上一个正式候选：DDL、克隆、JOIN、租户正式恢复同样 70 份比较，其中 20 份新增通过，原通过项无丢失；`optimistic/atomicity.sql` 因整个乐观域超时失去正式报告，仍有诊断完成记录。四个超时域 DML、乐观事务、optimizer、悲观事务分别缺 49 / 22 / 21 / 42 份报告，仅有 2 / 10 / 7 / 21 份诊断完成记录。其余零比较为快照 68、租户 11、访问控制 18 份异常，以及 7 份上游忽略和 1 份确无语句。乐观域末尾在 `optimistic/insert.test:225` 的自读插入出现 JDBC 6 秒超时，下一项与 DML 自读插入一起取证；租户与快照的创建/恢复前置单列。

`zero-tenant-{fixed-mo,frozen}-{cluster,restricted,restore}` 单跑三个原件。固定 MO 分别 17、125、34 条完整匹配，候选分别为 3/7/7、4/8/113、10/3/21（匹配 / 差异 / 异常）。`tenant/clustertable.sql:3` 和 `zz_accesscontrol/account_restricted.sql:16` 的 `CREATE ACCOUNT ... COMMENT` 被候选拒绝；后续租户登录未建立。快照原件前置账号曾成功登录并写入，候选在 `:20` 拒绝读取该快照、`:22` 返回 `V2 source account identity changed`，第 25 行无法登录已删除的账号。`engine/accounts.rs::Account` 的持久定义无注释字段且拒绝未知字段。补行为需单独审议目录的兼容读写与降级策略；恢复需先确定账号、对象和权限归属及跨版本拒绝策略。两处保留原鉴权与目录约束。

安全域的独立正式入口补上原 `security/password.sql:1` 的 `dump` 夹具。固定 MO 为 150/150；同一普通 `359e56fa…` 在 `security-formal-before` 为 10 匹配 / 0 差异 / 0 忽略 / 140 异常，`security-formal-after-{1,2}` 两轮均为 87 / 63 / 0 / 0，计划文件均已参加比较，仍退出 1。`security-fixture-isolation/formal-identity-audit.txt` 核对固定 tester、原件、普通制品、严格元数据、UTC、6 秒时限和原例身份；同目录选项反例、114 项 Python 检查及两轮真实登录通过。既有正式套件报告保持原样。下一冻结件在正式全套使用此映射，另验首个产品差异 `password.sql:21` 的变量展示。

### 批量主键查找的目录读取

`target/mo-regression/column-primary-lookup/` 的实际 SQL 回归在 48 行复合键插入读了 48 次同快照目录，`red.exit=101`；修后目录只读一次，`green.exit=0`。保留逐键版本、热点/冷块定位、事务私有覆盖及重复键判定。冷块变更及重开、复合键溢写、提交版本索引、私有追加扫描、宽主键、并发和 16 路真实 RESTORE 强杀均通过；见 `nearby-*.exit` 和 `wire-restore.exit`。普通制品 SHA-256 `359e56fad0b7d0ed415b82bc2954e08f7364e4181e3b6e4f6f68c81f5fbb7ee1`，源码差异 `1d997937b29893d034aa05e554ba8facf3286dc5855a3b5c7b67e8a057f539ce`。

同件 `after-{1,2}-composite` 的两轮真实客户端均看到提交前写者聚合 `49 / 146 / 0 / 48`、独立读者 `1 / -1 / 0 / 0`；迟到的重复键报 1062，后续提交和下一次插入合计 `97 / 1322 / 0 / 48`。固定 MO `fixed-mo-composite-v4` 同样验证隔离、重复键与提交，并对 `ROLLBACK TO SAVEPOINT` 报 20101，和候选差异独立记录。`after-{1,2}-dml` 验证相邻的迟到赋值错误、保存点、回滚和重开。两轮 `after-{1,2}-blockfilter` 的 6 秒客户端探针仍在原第 11 和第 75 行报 2013；固定 MO 确认 1,000,000 和 525,601 行。同件原件的 `official-audit.txt` 核对严格元数据及输入身份：`blockfilter.test` 为 9 匹配 / 44 差异 / 2 异常，首差第 6 行候选拒绝 `CLUSTER BY`；`index.test` 为 92 / 36 / 1，首差第 11 行；`update_workspace.sql` 45/45，`metadata` 34/34。四项与修前相同。保留聚簇语法和大写入时限两项缺口。

同字节 `primary-catalog-suite` 退出 1，`identity-audit.txt` 核对 72 域和 1,009 对原件。正式统计 46,280 匹配、18,468 差异、599 忽略、17,003 异常，仍有 239 份零比较。与上一候选仅三份正式文件计数变化：`disttae/.../partition_state_primary_key_index_filter.sql` 增 10 项匹配，`fulltext/fulltext.sql` 丢 1 项匹配，`subquery/subquery-with-in.sql` 增 1 项匹配。DML、乐观、optimizer 分别缺 49、22、21 份正式报告；悲观域另缺 42 份。悲观域从超时变为 tester 主进程在 89.60 秒退出 1：`primary-catalog-suite-032/tester.log` 记录清理 `ddl_retry` / `dedupjoin` 时仍处于事务，`drop_table.sql:8` 的 `BEGIN` 超过 6 秒，重连设置 `drop_table` 失败，JVM 抛出 `unknown database drop_table`，未写正式报告。该正式日志给出失效链；隔离真实客户端随后复现了手动提交模式保留和百万行提交阻塞，见[悲观事务账本](../../docs/full-capability-gaps.md#悲观事务组原件首轮人工审阅)。下一项在新冻件按原 6 秒时限复验，并单独跟踪事务内删表。

同件 `column-primary-lookup/check.exit=0`：114 项 Python 测试、183 个 Rust 测试制品共 2,013 通过、0 失败、60 条件忽略，以及 fmt、Clippy、恢复特性编译、普通构建、Go race 和 vet 均通过。`complete.txt` 确认整仓后源码补丁相同；重建 `bin/mors` 与冻结件逐字节一致。

### 同表列存发布集中刷新目录

`target/mo-regression/row-publication-token/`：固定 MO 同驱动验证写入和提交的隔离、重复键及发布后读回，见 `column-primary-lookup/fixed-mo-composite-v4.log` 和 `pessimistic-autocommit-chain/mo-million-v2.log` 的对应场景。真实 SQL 的 25,000 行复合键提交在修前分别写入表变更序号和热索引标记 25,000 次，`red.exit=101`；修后各写一次，`green.exit=0`。连续同表行仍逐行验版本、推进计数和维护索引，表级值在离开该表或结束提交准备时写入同一原生事务。实际字节布局、原生锁、同步 WAL 和原子可见性保持。标记、取消、损坏拒绝、配对、进程、格式及 16 路真实 RESTORE 强杀检查均退出 0。

普通制品 SHA-256 `7d6bdf42bc09f10b768908578cc0fac21513b5f9699d545c041791dca7e38a7a`，`source.patch` SHA-256 `62c53b837dcc79ac7880269dbc2446fa989d08cd6e450654cd6230af12515e22`。`after-{1,2}-composite` 和 `after-{1,2}-security-fixture` 的双轮客户端均退出 0。`after-{1,2}-self-insert` 中 262,145 行显式提交均在 6 秒内完成，262,144 行自动提交一轮返回 2013、一轮成功；524,289 行显式自读插入两轮均成功暂存，随后 `COMMIT` 各报 2013。`after-{1,2}-pessimistic-begin` 的百万行前事务两次由后续 `BEGIN` 提交时均在 6 秒返回 2013；独立连接在此之前不可读取该表。`after-{1,2}-blockfilter` 两轮在原第 11 和 75 行均报 2013；探针退出 0 表示已捕获并记录该结果。这些超时继续作为缺口。同件 `make check` 退出 0：114 项 Python 检查、183 份 Rust 测试汇总（2,013 通过、60 忽略）、Go race 与 vet。`row-publication-token/complete.txt` 记录门禁后源码补丁和普通二进制分别与冻结副本逐字节一致。

同件 `target/mo-regression/row-publication-phase-diagnosis/` 以 75 秒诊断时限、真实客户端在隔离实例重放百万行 `BEGIN`；耗时 30.019524 秒，回滚新事务后独立连接读回已提交的首、中、尾主键。`coincident-processes.log` 记录同时运行的 Rust 测试负载，此耗时只用于定位阶段。`million-begin-instance/begin-{00..15}.sample`（开始至约 19.5 秒）主栈为逐行发布，覆盖行头/版本读取、RocksDB 写批索引查询及写锁；第 16 份采样出现由逐行发布到原生提交的切换，第 17–24 份主栈为原生提交，包含同步日志写入与事务键跟踪清理。合并预检在首份采样前已结束，逐行发布与原生提交各跨越 6 秒以上。RocksDB 11.8.1 的 `TransactionBaseImpl::MultiGetForUpdate` 先逐键 `TryLock`，再逐键 `GetImpl`；事务 C 接口没有写批索引开关。单换接口不会消除这些工作。下一项分别核定已验证不重叠键的读写批次边界与原生日志字节/清理成本；行锁、写集预算、原子性和同步日志均保持。私有追加覆盖触发读预算是另一阶段，先按追加前缀复用的独立反例推进。

`target/mo-regression/blockfilter-phase/{mo,mors}.{log,exit}` 用相同两条官方原语句另做显式事务诊断。第 11 / 75 行分别暂存 1,000,000 / 525,601 行：固定 MO 暂存 0.705 / 0.347 秒，提交 0.004 / 0.011 秒；普通件 `7d6bdf42…` 暂存 3.742 / 3.411 秒，提交 24.573 / 12.495 秒。两端均验证独立连接在提交前读零、提交后读到全部行。`mors-instance/commit-11-03.sample`、`commit-75-03.sample` 在跨过第 6 秒的窗口仍见逐行写批索引维护；后续 `commit-11-10.sample`、`commit-75-05.sample` 进入 RocksDB 原生提交（包括写预写日志和内存表），末窗见事务清理。记录了并行构建负载；用 75 秒驱动所得结果只用于分段定位。第 11 行提交后的独立 `COUNT(*)` 在该次诊断还耗费 8.861 秒，跟踪为独立读路径；正式 6 秒探针仍以两个原 INSERT 均报 2013 为准。下一项优先量化每行物理键写入的重复检查，再测原生写入与清理的可优化量。

同字节九个定向范围见 `row-publication-token/official-audit.txt`。`update_workspace.sql` 为 45/45，`metadata` 为 34/34；`delete.test` 与 `optimistic/insert.test` 各到达 90 秒上限且无正式比较报告。`delete_workspace.sql` 为 10 匹配 / 8 差异 / 1 异常，`replace_workspace.sql` 为 14 / 4 / 1，均首差第 7 行。`blockfilter.test` 仍为 9 / 44 / 2，`index.test` 仍为 92 / 36 / 1。`security` 的正式 `dump` 入口为 87 / 63 / 0，首差第 21 行，所有语句参加比较。九个范围的严格元数据、固定测试器、原件及候选身份一致。

同字节正式 `row-publication-suite` 退出 1：46,357 匹配、18,532 差异、599 忽略、16,862 异常、239 份零比较。`identity-audit.txt` 核对 72 域与 1,009 对原件；`formal-previous-delta.json` 保留逐文件差分和零比较队列。DML、乐观事务、optimizer 分别超时且缺 49、22、21 份报告；悲观事务仍在 `drop_table.sql:8` 经 6 秒断连、重选库失败，缺 42 份报告。已比较文件和通过文件集合均保持。与上一件相比，安全域的引导身份变更消除了 140 条异常；`fulltext/fulltext.sql:414` 本次没有触发旧件超时；`subquery/subquery-with-in.sql:1123` 两件均超时，本次相邻第 1124 行新出现结果差异。`subquery-update-timeout/{reference,previous,row-publication}.{log,exit}` 隔离重放原件第 1117–1124 行：固定 MO 在 0.195 秒确认更新、读回 20；两代候选均由同一 6 秒驱动报 2013，独立连接在随后四次读到未更新值 90,001，末行主键也保留原值 100,000。该读回差异可由两代同样的 UPDATE 超时复现。

`target/mo-regression/subquery-update-phase/` 另用显式事务、75 秒诊断时限隔离原第 1123 行：固定 MO 更新 100,000 行耗时 0.158106 秒，写者和独立读者提交前分别读 20 与 90,001，0.004455 秒提交后独立读者读 20。普通发布件在 `UPDATE` 阶段耗尽 75 秒，未到提交；第 5 与 64 窗口分别有 162、166 次栈采样落在 `apply_target_writes` 中按新键遍历旧键映射的调用点。源码对每条新键逐个试探来源和血缘。下一批将按新键直接查找该来源，保留旧行身份、重复键检验、索引维护及原子提交。

### 密码策略变量复用会话和全局读视图

`target/mo-regression/password-policy-show/`：固定 MO 在普通用户的只读事务中读到会话连接时的长度 8、当前全局长度 13，重连时会话值为 13；双租户探针核对其他租户与系统值独立。旧件真实客户端返回 1235，精准 Rust 会话用例同样以 1235 失败（退出 101）。新实现复用现有策略目录读，只在会话内保存显示快照；显式 GLOBAL 读当前已提交值。范围内 LIKE 保留大小写、`%`、`_` 和空结果列元数据。持久策略及密码写入语义保持。

普通件 `4373b74f4031e3624401d4b47ab0caf5168c3d3d1717563de9bfcd9e076e7757` 的精准、策略、密码历史、空闲时限和 `make inventory` 均退出 0；两轮各三个真实 PyMySQL 场景均通过。`official-audit.txt` 核对固定 tester、严格元数据和原件摘要：`security/password.sql` 的 22 条显示语句全部从差异恢复为匹配，固定 MO 也是 22/22；该域总计 109 匹配 / 41 差异 / 0 异常，退出 1，首差移至第 24 行。`metadata` 仍 34/34；`system_variables.sql` 83/92/0，`system_variables_new.sql` 43/97/0，两份分别首差第 7、10 行。下一项区分用户创建的准入规则、错误码、文案和目录可见性。`check.exit=0`：同件通过 `make check`，含 114 项 Python、183 个 Rust 测试制品（2,014 项通过、60 项条件忽略）、Go race、`go vet` 与恢复特性编译。门禁完成后普通重建与冻件、源码差异与 `source.patch` 分别通过 `cmp`；见 `sha256.txt` 和 `complete.txt`。本件回放上述四个固定范围，正式全套由后续候选复验。

### 暂存列存 UPDATE 的目标行血缘

`target/mo-regression/staged-update-lineage/`：固定 MO 的 100,000 行原例在显式事务中耗时 0.158106 秒完成 UPDATE、0.004455 秒完成 COMMIT；写者私有读 20，独立连接在提交前读 90,001，提交后读 20。普通前件 `7d6bdf42…` 的 UPDATE 耗尽 75 秒诊断窗口。精准 Rust 会话回归在修前按目标逐个扫描来源，129 个新目标探测 8,385 次（退出 101）。修复从旧行提供的键及血缘建立反向索引，保留同键修改的行身份、移键、碰撞拒绝、失败回滚和原格式；同一回归只作 129 次探测（退出 0）。相邻暂存、行锁、配对、进程与 10 项索引测试、`make inventory` 和 16 路 RESTORE 进程强杀检查均退出 0。

普通件 SHA-256 `4071ee1368b0c6e7e235b47036246812f62d1c328f09f22db9c246c8a51dbd36`，源码差异 `fce53516dff9bcc7d96cd51fa41022c8f4f02e56ac04f6cf400fea8ad6cb0313`。同源串行 `make check` 退出 0：Rust 2,015 通过、60 忽略，Python 114 通过，Go race 测试和 vet 通过；整仓门禁后比较冻结源码与重建普通二进制，逐字节相同（`complete.txt`）。同件固定原件、严格元数据和六秒 JDBC 下，`dml/update/update_index.test` 为 148/148、`metadata` 为 34/34，均退出 0；`subquery/subquery-with-in.sql` 为 713 匹配、零差异、21 忽略、1 异常（第 1123 行超时），`optimizer/index.test` 为 92 匹配、36 差异、1 异常，均退出 1。`optimistic/insert.test` 达 90 秒领域上限，无正式报告，仍退出 1。各范围独立 `summary.json` 与冻结身份保留在 `staged-update-lineage-{indexed-update,metadata,subquery,index,optimistic}/`。

`wire-six-second-{1,2}.log` 的独立真实客户端重放原例第 1123 行分别在 6.001 / 6.003 秒报 2013。`wire-explicit-phases.log` 的显式 UPDATE 在 3.480 秒报 1037 `SQL transaction workspace limit exceeded`，未走到 COMMIT。`autocommit-phases.{log,exit}` 的同冻件诊断用 75 秒读时限：UPDATE 7.761548 秒确认 100,000 行，另一连接准确读回 20 及末行 `task_id=0`。七份采样见 `autocommit-phases-instance/update-*.sample`；早窗在行修改收集中重复解析同一目标列存表，随后进入二级索引、逐行发布及 RocksDB 原生提交。采样栈重叠，耗时不作加总。下一项验证语句固定视图下复用目标目录解析；显式事务独立归因于具体写集或锁预算收费。诊断使用宽时限，原六秒和完整门禁缺口保持。

`target/mo-regression/update-workspace-charge-reference/` 用同一普通冻件和固定 MO 分开测 100,000 行合成表。固定 MO 对无二级索引和有二级索引表均完整更新 100,000 行。普通件无二级索引时 25,000 行通过、50,000 行起报 1037；有一个普通二级索引时 128 行通过、25,000 行起报同错。所有失败轮均实测整句无私有变化，原事务内随后更新一行成功，独立读者及回滚后读取均为零。两端探针退出 0，表示读数、错误和回滚断言成立；6 秒目标仍由原时限证据评估。已证实无二级索引仍可达资源上限，二级索引会降低上限触发的行数。`{mo,mors}-control.log` 保持同一范围和 100,000 匹配行，只把赋值改为原值；两端两张表均成功，候选仅在实际改变行值时报 1037。来源与源码一致：主键 `id <= …` 在 `row_lock_sql::candidate` 构建范围锁，`SqlWrites::put_kv` / `put_column` 分别对变更及撤销分配工作区；原例末窗采样也命中 `write_regular → put_kv`。两份控制探针退出 0。

同一普通件的 LLDB 诊断 `workspace-budget-lldb-v3.py` 在 `TxnBudget::reserve` 的拒绝分支采集寄存器和调用栈；`reserve-disassembly-symbol.log`、`put_column-disassembly.log` 和 `put_kv-disassembly.log` 可校验分支、调用点和预算入参。无索引表先在 `put_column` 的驻留条目扣费失败：已用 33,554,373 字节，请求 530；有索引表先在 `write_regular → Table::remove → put_kv` 的撤销记录扣费失败：已用 33,554,292 字节，请求 501。两次均为事务本地工作区 33,554,432 字节上限（`kind=0`）。`lldb-wire-v3.exit=0` 表示真实客户端验证到两次预期 1037、无私有残留、外部读零及回滚；`lldb-v3-instance/initial.server.log` 有两次命中且隔离进程退出 0。每个行数使用新表的诊断 `workspace-commit-fresh.py` 两端退出 0；候选可在单次 UPDATE 中写入的样本均能提交，另用分批写扩大事务净写集。`{mo,mors}-commit-accumulated-v2.{log,exit}` 两端退出 0：固定 MO 的六项均提交；候选无索引 30,000 行、有索引 15,000 行提交成功，无索引 45,000/50,000 行、有索引 25,000 行成功更新后在 COMMIT 报 1037。前两次候选触及 `StagedWriteTxn::replay_into` 的重放预留（已用 22,759,262/25,289,262，请求 19,721,682/21,916,682 字节）；有索引 25,000 行先触及 `snapshot_state` 的拷贝预留（已用 22,689,112，请求 15,875,154 字节）。失败提交后写者仍能读到完整私有变更，外部为零，ROLLBACK 后私有也归零。索引 35,000 行候选在第六条 UPDATE 报错，读回前五条的 25,000 行，失败批为零。下一项先评估在现有提交边界复用只读写集遍历，减少整份快照复制；语句规模另评估有界行及索引撤销，共用格式变化前先报方案。当前 1037 缺口仍在。

### 私有列存读取的稀疏覆盖

普通 `d1520fee6904358165334c4aaeab7705d8073d502116930faf346ad0666f5149`、源码差异摘要 `aaf68603c6b02b5a8867b52a98b96eea5d3750c36f53a2455d56f6ca067165b9`。`target/mo-regression/private-sparse-scan/` 保留精准回归：已提交行、私有追加和少量改写合并时，修前小版本预算报 `1037/HY001`，修后通过同一合成 SQL。读取只为首个覆盖起的后缀建版本索引，此前的单调追加仍逐片读取。相邻的取消、损坏、重开、格式、保存点和 16 路 RESTORE 进程恢复专项均退出 0。`make inventory`、`make check` 退出 0，`complete.txt` 确认门禁后的普通制品和精确源码差异与冻件一致。

固定 MO 对照和修前 `7d6bdf42…` 的结果见 `target/mo-regression/private-sparse-scan-reference/strict-{mo,mors}-v2.{log,exit}`。新普通件的 `wire-sparse-{1,2}` 两轮均在六秒客户端时限下确认 430 万行追加及 1,000 行删除；写者读回 `4,299,001 / 0 / 4,300,000`，独立读者始终读到一条已提交基线，回滚后恢复同一基线。`wire-exact-{1,2}` 同时确认低量对照与原件 819.2 万行的前置 INSERT 在第 7 行报 2013；其退出 0 表示诊断断言成立。

严格原件 `private-sparse-scan-workspace-update` 45/45、`private-sparse-scan-metadata` 34/34；DELETE 工作区为 10 匹配、8 差异、1 异常，REPLACE 工作区为 14、4、1，`optimizer/blockfilter.test` 为 9、44、2。`dml/delete/delete.test` 和 `optimistic/insert.test` 到达 90 秒预算且无正式比较报告。下一项区分更大语句的暂存与逐行发布成本，并按原时限复跑；提交全量预检保持原约束。

### 暂存 COMMIT 的复制开销：普通件临界反例

`target/mo-regression/staged-replay-reference/{mo,mors}-v2.{log,exit}` 使用同一六秒 PyMySQL 探针，按每条最多 5,000 行更新无二级索引临时实例中的合成表。固定 MO `f964de9b…` 的 30,000 / 38,000 / 45,000 行均在 COMMIT 后由第二会话准确读回；普通候选 `d1520fee…` 在 30,000 行提交成功，38,000 和 45,000 行的 UPDATE 均完成，但 COMMIT 立即报 1037。候选拒绝后写者仍见所有私有行、第二会话读零，ROLLBACK 后写者也读零。两份探针退出 0，代表上述预期得到验证。34,000 行也可以提交，保留在第一轮 `mors.log`；第一轮探针因预期该样本应拒绝而退出 1。下一步复验去掉 COMMIT 整份副本后，38,000 行能否在原工作区上限内完成，并守护仍超限时的原子性、预算、锁和连接活性。45,000 行以及单语句写集开销继续待验。

### 暂存 COMMIT 复用写集

普通件 SHA-256 `24e58e0b42d234656756d412b724991270a8a205f382e5039fff463da1f05898`、源码差异 `2b87d3c4832f1cbb08b180f21fc32b57181a87018c2efbc9a2d067b63c5a5449`。`target/mo-regression/staged-replay-borrowed/` 保存 `before-wire`、`exact-mo`、`red-update`、`green-update`、`wire-reap-{1,2}` 的原日志与退出码。原重放先复制写集索引并占用临时工作区，再收原生重放缓冲费用；提交和原生事务提升现在借用暂存数据，保留原生缓冲收费、租户和目录鉴别、原行身份、取消、同步提交以及读取扫描独立快照。单事务 32 MiB、实例 128 MiB 和六秒客户端读时限均保持。

| 分批更新行数 | 固定 MO COMMIT | 直接前件 `8a0a7d56…` | 新普通件两轮 |
| --- | --- | --- | --- |
| 30,000 | 0.050 秒 | 0.633 秒 | 0.772 / 0.772 秒 |
| 38,000 | 0.050 秒 | 1037 | **1.040 / 0.898 秒，均提交** |
| 45,000 | 0.054 秒 | 1037 | **1037 / 1037，均可完整回滚** |

每轮提交前由独立连接读到旧值，成功后检查 50,000 个唯一非空主键的计数、范围与行值差异为零。45,000 行两轮都保留写者私有值，读者没有看到部分发布，`ROLLBACK` 后两方读到原值。主动 `SIGKILL` 回收普通实例进程后重开，38,000 行提交与 45,000 行回滚结果均完整。测试覆盖进程故障；未覆盖掉电。精准分批 UPDATE 回归修前退出 101、修后退出 0，验证原生重放额度刚好可用与少一字节的两侧；事务近邻、格式、索引、准入取消和 16 路 RESTORE 进程恢复通过。

同一源码的 `make check` 退出 0：114 项 Python，2,018 项 Rust 通过、60 项条件忽略，格式、Clippy、RESTORE 特性编译检查、普通构建、Go race 测试和 vet 均通过。门禁后普通重建和冻结 `mors` 逐字节相同，源码有效差异与 `source.patch` 逐字节相同；`check.log`、`check.exit` 和 `complete.txt` 保存完整证据。

#### 同一冻结件的原件与 72 域差分

固定 MO 源码 `f964de9b…`、tester `309a0ca6…`；原 case/result 和资源树分别为 `6b3e662f…`、`995af3b0…`。用严格元数据、`REPEATABLE-READ` 和六秒 JDBC 读时限。`suite-audit-retry.txt` 核对全部 72 个子报告的制品、测试器编译与补丁摘要、环境和输入；定向原件先跑，正式套件并行度 2、每域 90 秒。定向记录独立保存。

| 定向原件 | 匹配 / 差异 / 忽略 / 异常 | 首差或截断 |
| --- | --- | --- |
| `dml/update/update_index.test`、`dml/update/update_workspace.sql` | 148 / 0 / 0 / 0、45 / 0 / 0 / 0 | 严格通过。 |
| `dml/delete/delete.test` | 无正式比较报告 | 第 184 行自读 INSERT 首次超过六秒，第 198 行 COMMIT 另一次超过六秒；单文件达到 90 秒。 |
| `dml/delete/delete_workspace.sql` | 16 / 3 / 0 / 0 | 本轮第 7 行 8,192,000 行前置 INSERT 参与比较，三条差异全为故障注入函数。历次前置写入超时的记录保留；本轮未证明其归因于 COMMIT 修复。 |
| `optimistic/atomicity.sql` | 124 / 35 / 0 / 1 | 第 78 行是显式事务内二级索引 DDL 限制。 |
| `optimistic/insert.test` | 无正式比较报告 | 第 219 行自读 INSERT、第 235 行 COMMIT 各超过六秒；后续计数偏差须沿该事务顺序判读，单文件达到 90 秒。 |
| `pessimistic_transaction/autocommit_isolation.sql`、`pessimistic_transaction/drop_table.sql` | 204 / 4 / 13 / 0、17 / 3 / 0 / 0 | 第 327、9 行分别触发显式事务内列存 DROP 限制。 |
| `optimizer/group.test`、`optimizer/index.test` | 26 / 20 / 0 / 0、92 / 36 / 0 / 1 | 分别在第 21 行缺 `CLUSTER BY`，第 11 行原 100,000 行复合索引写入仍超预算。 |
| `metadata` | 34 / 0 / 0 / 0 | 严格通过。 |

正式 `staged-replay-borrowed-suite` 退出 1，`status=failed`。与 07:32 的 `row-publication-suite`（普通 `7d6bdf42…`）逐文件比对：**原有通过丢失 0、首次正式比较 0**；通过集合仍是 212 份，零比较集合仍是相同的 239 份。零比较包括 97 份异常、94 份域到期未比较、40 份仅有 tester 比较日志、7 份上游忽略和 1 份无语句；另有孤立 `function/func_args_length.result`。DML、乐观、optimizer 分别截断在 `delete.test`、`insert.test`、`index.test`；悲观域基线因重连后 `drop_table` 库不存在而提前退出，本轮在 `drop_table.sql` 达到 90 秒且仍缺正式报告。`snapshot` 的账号恢复后登录级联影响 68 份，`tenant` / `zz_accesscontrol` 的账号注释前置条款级联影响 11 / 18 份，见缺口账本的独立审批停点。

正式计数为 46,393 匹配、18,495 差异、599 忽略、16,863 异常。仅两个文件计数变化：`security/password.sql` 增加 36 条匹配，其严格 `success.txt` 和 `error.txt` 与直接前件 `role-ddl-suffix-security` 逐字节一致；`git4data/clone/clone_can_rollback.sql:52` 在正式套件从已知故障注入语义差异变成六秒客户端异常。隔离原件 `staged-replay-clone-{baseline,candidate}-v2` 使用同一合成系统身份、严格元数据和 6 秒 JDBC：两件均为 18 匹配、24 差异、零异常，`success.txt` 与 `error.txt` 逐字节一致；第 52 行两件均执行成功，固定原件预期注入错误。隔离执行未复现全域中的客户端超时；故障注入语义差异独立保留。**本次 COMMIT 的产品修复归因限于上表 38,000 行合成协议反例；已证实由本次改动修复的官方比较项为零。** `staged-replay-borrowed/` 的 `lost-passing-files.json`、`first-comparison-files.json`、`zero-comparison-files.json`、`formal-file-count-delta.json`、`product-fixes-verified.json` 和 `file-attribution-audit.txt` 保存审计依据。

### 同件自读 INSERT 的六秒提交采样

冻结普通 `24e58e0b…` 在两个独立实例复用了 `optimistic/insert.test:181,219,232,235` 的建表、`BEGIN`、自读 INSERT 与 COMMIT；种子及额外私有标记为合成夹具。两轮写入暂存 524,289 行用时 2.998 / 3.390 秒。提交前写者读到 1,048,578 行（和 274,878,431,232，范围 0–524,288），独立读者仍只见 524,288 行（和 137,439,215,616，范围 1–524,288）。COMMIT 分别在 6.001 / 6.009 秒报客户端 2013；这两轮没有判定断连后的最终发布结果。此前同输入固定 MO 记录见 `target/mo-regression/self-read-insert/mo-v2.log`。

`target/mo-regression/large-row-publication-reference/` 保存早、中窗口；`large-row-publication-late-reference/` 保存第二轮第 4.85–5.85 秒附近的窗口。三个窗口都观察到 `commit_sql_write → apply_cancellable_sql_column_rows → RowPublisher::apply → commit_row_with_head`，其下进入 RocksDB `PessimisticTransaction::TryLock` 与 `PointLockManager::TryLock`。末端窗口仍在准备原生事务的行写集；该窗口未测到同步 WAL，最终同步成本保留为独立问题。两个探针退出 0 表示成功复现六秒超时并取得采样，COMMIT 本身未获确认。该诊断独立于正式报告。

**断连后的提交结果（诊断变体）。** 同一普通 `24e58e0b…` 与同一六秒时限，用额外的 `tx_marker` 表点读事务发布。`target/mo-regression/large-row-publication-disconnect-reference/wire-v3-{1,2}.{log,exit}` 两轮均在 COMMIT 前从独立连接读到空标记与旧表，COMMIT 在 6.000974 / 6.002881 秒报 2013。新的六秒连接立即点查仍为空；约两秒后两次均读到 `(1)`，新写者插入独立哨兵各约 1.2 毫秒，之后标记仍可见。客户端超时后该合成事务继续发布；六秒整表值聚合在两轮均再次报 2013，完整值读回仍未验证。额外标记是同一事务的原子发布探针，单列于正式原件；输出包含六秒超时和成功读到标记，退出 0 表示诊断完成。

### 管道拼接的严格原件基线

`target/mo-regression/pipe-concat-fixed-mo-{from,dml-subquery,operator}/summary.json` 与 `pipe-concat-before-{from,dml-subquery,operator}/summary.json` 使用一致的原件摘要、固定测试器、严格列元数据和六秒客户端。固定 MO 分别为 75/75、113/113、120/120，均退出 0；普通修前件 `d1520fee…` 分别为 73/2、110/3、98/22（匹配/差异），均退出 1，且无忽略或异常。`subquery/from-subquery.sql:53,54`、`dml/select/subquery.sql:53,54` 以及 `operator/operator.test:76` 出现管道表达式差异；同文件的其他差异独立跟踪。`pipe-concat-reference/{mo,mors,mo-predicates,mors-predicates}.log` 保留真实客户端上的固定优先级、字符串结果及错误。下一项复用现有 CONCAT 和谓词执行，保留持久视图限制，然后用同一普通候选复跑这些原件及 `metadata`。

### 角色语句尾随普通注释

普通制品 SHA-256 `8a0a7d56d42039c34213e2835f5be24ea781810764bc53bfa1c4bed5ca20870d`，有效源码差异 `d68ff934c4acfcffbd818ec12b845c9710d768085cd13b7d12452aeac463bf20`。`target/mo-regression/role-ddl-suffix-reference/` 保存固定 MO 与普通修前 `4373b74f…` 的隔离客户端对照：尾随 `--`、`#` 或普通块注释时固定 MO 能创建用户，修前返回 1235。Rust 在既有角色语句分派内区分尾部普通注释与内部注释、版本注释及 SQL 续写，沿用鉴权及单语句检查。

`target/mo-regression/role-ddl-suffix/` 的精准红测退出 101、绿测和近邻退出 0；同件两轮真实客户端分别验证普通尾注释、无权身份、第二条语句拒绝和目录读回。固定 `security/password.sql` 从 109 匹配、41 差异增至 123 匹配、27 差异，零异常；15 条 CREATE USER 的成功／拒绝分类与固定 MO 一致，四组目录读回精确一致。严格首差第 24 行是密码诊断文案，本批保留口令不回显；内部注释、版本注释及余下策略差异单列。`metadata` 34/34。`make check` 退出 0：114 项 Python、2,017 项 Rust 通过、60 项条件忽略，Go race/vet 和格式通过；门禁后源码与普通制品均逐字节核对。下一优先项为暂存 COMMIT 的工作区复制。

### 只读表约束目录

冻结普通制品 `d462cbb3fe22e5c4b153f4ceb765f102ec7b1228a85390d7fb7adf1f90aac620`，有效源码补丁 SHA-256 `9338f1d911219d3b72b22130eea55001293928639f089c8c685c162aaf8d6dc9`。`target/mo-regression/table-constraints-projection/` 保存红测退出 101（原 1235）、绿测退出 0（4 项）和真实客户端报告。固定 MO 的 `pkg/util/sysview/predefined.go:525–533` 用 `mo_indexes` 的索引列行投影约束；Rust 当前账号扫描复用 `visit_index_columns` 及事务视图，保留原授权、持久格式、预算和取消机制。

同件两轮真实客户端退出 0，结果逐项一致；36 步固定 MO 对照中 32 步完全匹配，直接前件 `24e58e0b…` 的十个 1235 场景变为准确匹配。普通角色直读底层目录和基表保持 20101；提交前另一个连接看不到新增索引，回滚恢复旧行，第二租户同名表各见自身。SQL PREPARE 执行的行内容一致，`SELECT *` 列名大小写仍不同。`SHOW COLUMNS` 宽度、可空和列名显示有差异；全库包含的系统目录行也有差异，候选只返回十条合成用户表约束。探针对照、输入摘要、原件严格成功/错误前后差及每组日志摘要见 `targeted-audit.json`。

| 严格固定范围 | 结果（匹配 / 差异 / 忽略 / 异常） | 退出 |
| --- | ---: | ---: |
| `mo_cloud/information_schema.sql` | 8 / 0 / 0 / 0 | 0 |
| `table/system_table_cases.sql` | 52 / 7 / 0 / 0 | 1 |
| `database/system_table.sql` | 40 / 0 / 1 / 0 | 0 |
| `metadata` | 34 / 0 / 0 / 0 | 0 |

`mo_cloud/information_schema.sql` 新增严格通过第 54 行，保留全部原通过项。`table/system_table_cases.sql` 同样保留 52 个原通过项；第 89 行从 1235 变为计数 0，固定原件预期 134，仍属差异。另六处首尾一致地保留 `schemata` 的 `mo_task` 和三张系统表定义差异。

同一制品正式 72 域退出 1；1,009 对原件清单、固定资源、tester 及各域制品身份通过审计。正式结果：35,590 匹配、14,621 差异、374 忽略、16,867 异常；通过文件 116 份，零比较 468 份。DML、乐观事务、悲观事务、optimizer 和 `function` 达到域时限。对照 07:32 的 212 / 239 / 4 和直接前件，均有 97 份原通过丢失：`function` 的 96 份因域超时缺正式报告；`operator/in_range_operator.sql` 在第 522 行百万行写入时触发 JDBC 6 秒时限，第 523–526 行随后读得 0。`function` 共 229 份失去正式比较；首次获得正式比较的文件为 0。唯一可归因的正式修复是 `mo_cloud/information_schema.sql:54`，详见 `product-fixes-verified.json`。两套逐文件清单分别在 `delta-from-row-publication-suite/` 和 `delta-from-staged-replay-borrowed-suite/`；隔离复跑的结果保留独立记录。

同件 `make check` 退出 0：114 项 Python、2,019 项 Rust 通过、60 项条件忽略；格式、Clippy、RESTORE 特性检查、普通构建、Go race 和 vet 通过。`complete.txt` 确认门禁后普通二进制和有效源码补丁分别与冻件逐字节一致。

`operator/in_range_operator.sql` 的两次隔离单文件回放均退出 0，直接前件 `24e58e0b…` 为 31.621 秒，候选 `d462cbb3…` 为 30.891 秒。两份均为 368/368；严格 `success.txt` 与 `error.txt` 逐字节一致。隔离运行未复现第 522 行写入超时，正式 operator 的一次差异及其级联计数保留原样。

正式 `function` 日志在 `func_datetime_timestampdiff.test` 开始后截断。96 份原通过中有 20 份在截断前已记录与基线相同的逐文件完成计数，另外 76 份没有完成记录。`func_aggr_count/max/min/avg` 四份合计 75.491 秒，直接前件的相同四份合计 34.444 秒；这些原件含 100,000 行序列写入或多轮自读 INSERT。同件隔离 `table-constraints-loss-after-function` 在 45.120 秒完成，退出 1 代表保留原有比较失败。231 份正式文件报告的计数逐份与两个前件相同，96 份原通过全数恢复；域合计 10,782 匹配、3,890 差异、225 忽略、1 异常，无超时、漏报或 runner 基础设施错误。与直接前件的严格匹配文本逐字节一致，失败的文件和行号相同，三条错误文本只变化在执行时采集的 `NOW()` 值。`lost-passing-isolated-audit.json` 对应全部 97 份失去正式通过的文件。隔离结果独立保留；正式 90 秒并行回放的失败仍成立，暂未进一步归因到负载或某个产品机制。

固定 MO 和冻结 `d462cbb3…` 的隔离探针均退出 0，见 `target/mo-regression/table-constraints-reference/system-index-{mo,mors}.{log,exit}`。固定 MO 的 `mo_indexes` 返回 144 行：134 行来自 `mo_catalog`（97）、`mo_debug`（4）、`mo_task`（4）和 `mysql`（29），其余十行为合成用户表索引。候选的 `mo_indexes` 只有十条合成索引；以 `table_id = rel_id` 连接时额外出现十条错误的系统关联。`tc_probe.parent/child` 的持久 ID 103/104 与 `mo_ccpr_log/mo_ccpr_tables` 的虚拟 ID 重叠，各错误关联五行。当前表约束投影直接从真实表目录枚举行，正确返回这十条用户约束。系统索引覆盖和公开目录 ID 的唯一性分别保留为缺口，修复目录身份前须评估旧数据和依赖方。

### 普通现态 Data Branch DIFF

冻结普通制品 `7837c58851474774596535144fd92db3dbb66af6f33e87620dcf74427a469396`，有效源码补丁 SHA-256 `d630085147c92ba507cb961b02c40463605d127b1bfa1d8fcff3efdec0c64cb0`。固定 MO 的 `pkg/frontend/data_branch_output.go:582–617` 建立直接结果字段，`pkg/frontend/mysql_protocol.go` 写入 MySQL 列定义。Rust 在同一读视图授权和读取两侧，Go 仅对 DIFF 直接结果映射类型、标志与显示字段。普通 SELECT 元数据保持原路径；持久格式、提交及历史输入保持原样。

`target/mo-regression/data-branch-direct-metadata/` 的真实 Go 客户端与 Rust 定向均退出 0。两轮六秒线包各严格匹配 17/17，修前有 12 处差异；覆盖 COUNT、SUMMARY、空结果、普通投影、TEXT、跨库、两侧独立授权和事务可见性。`targeted-audit.json` 核六份隔离原件的固定输入、测试器、元数据及逐行匹配：`git4data/branch/diff/diff_2.sql:14,17,30,33` 与 `git4data/branch/privilege/branch_privilege.sql:151,155,389` 的 **七条新匹配**在隔离和正式域均成立；六份原文件均仍退出 1，原已匹配断言全部保留。历史比较、列存分支 CREATE/MERGE、DIFF 写表和文件输出继续作为独立缺口。

同件正式 `data-branch-direct-metadata-suite` 退出 1：46,408 匹配、18,481 差异、599 忽略、16,862 异常；213 份文件通过、239 份零比较、4 域受阻。DML、乐观事务和 optimizer 超时；悲观事务在 `drop_table.sql:8` 的 `BEGIN` 超过 6 秒后重连，指定库 `drop_table` 不存在，测试器结束且未写正式域报告。两个差分目录均完成 72 域及 1,009 对原件身份审计。

| 逐文件差分 | 丢失原通过 | 首次获得正式比较 | 新增正式通过 | 已归因产品变化 |
| --- | ---: | ---: | ---: | --- |
| 07:32 `row-publication-suite` | 0 | 0 | 1 | 表约束 `mo_cloud/information_schema.sql:54` 由前件修复并保留，DIFF 七条由本件修复 |
| 直接前件 `table-constraints-projection-suite` | 0 | 229（均为 `function` 恢复覆盖） | 97（`function` 96，`operator/in_range_operator.sql` 1，均在 07:32 已通过） | DIFF 七条；函数域和 operator 的通过恢复独立记账 |

原始差分存于 `delta-from-row-publication-suite/`、`delta-from-table-constraints-projection-suite/`。其余匹配变化保留在 `assertions-now-matching-review.json`，其中安全差异来自较早候选，另有时序、缺对象级联和未归因记录。

同件 `make inventory` 与 `make check` 均退出 0：114 项 Python、2,021 项 Rust 通过、60 项条件忽略；Rust 格式、Clippy、RESTORE 特性编译、普通重建和 Go race/vet 均通过。`data-branch-direct-metadata/complete.txt` 记录有效源码补丁和重建普通二进制分别与冻结副本逐字节相同。

### SLEEP 的固定 MO 对照

`target/mo-regression/sleep-fixed-mo-func_sleep/` 的固定 MO 原件严格通过 64/64，六秒客户端、原测试器和比较设置保持不变。修前普通 `7837c588…` 的同原件为 26 匹配、38 差异、零异常，独立真实客户端 `SELECT sleep(0)` 报 1235。`sleep-geometry-reference/mo-cancel.jsonl` 另记固定 MO 的 `KILL QUERY` 返回 1105 `context canceled`，原连接随后可继续执行 SQL。

`target/mo-regression/sleep-fixed-mo-query-type-3/` 在固定 MO 上为 62 匹配、1 差异、1 异常；第 87 行原句 `SELECT sleep(15)` 在六秒 JDBC 上超时。这是固定参考自身的约束冲突。保留原件、预期和六秒配置，把此异常与候选的其他语义差异单独归因。

普通初件 `b1bac3d2…` 已通过专用原件 64/64，但真实客户端检查发现 `SLEEP(0.08)` 实际等待 0.162 秒，空表 `SELECT sleep(3)` 达六秒读超时。普通服务的 Go 红测用 `OpenService` 复现空投影超时；原因是通用列执行编译器在读行前尝试常量折叠。新冻件 `be979b34234fe92848e27a5852f54d255e7ab59fa9b6727c5ca72c63a623db6c` 回退至逐行执行，并在主键快速定位排除易变参数。`target/mo-regression/sleep-expression-service/` 保存红绿与独立普通实例证据：14 个固定 MO 核对样本匹配；空表 0.0013 秒，`SLEEP(0.08)` 0.084 秒，三行常量或列参数分别 0.160 和 0.157 秒。双轮断连各在 0.010 和 0.071 秒释放服务槽，观察者读到提交前旧值、回滚后旧值及随后写入的新值 `10 → 10 → 30`。SQL `EXECUTE … USING` 传入小数的类型差异仍存在：固定 MO 报 20203，候选等待并返回 0，按准备语句参数契约单列。显式选择逐行执行时，空表上的向量索引参数 `SLEEP(1)` 从 1.001 秒降到约 0.0004 秒；两行计算、普通常量与索引控制组的结果保持一致（`ivfflat-v3-*`）。

同件 16 份隔离原件的 `targeted-audit.json` 核对输入、tester、严格元数据和六秒时限：`function/func_sleep.sql` 再次严格通过 64/64（直接前件 26/64）；其余 15 份仍存在差异或异常。共审出 73 条含 `SLEEP` 的旧失败转为匹配，未发现旧成功转为失败。`DO` 仍为 0 匹配、2 差异；`statement_query_type_3.sql:87` 仍为六秒客户端异常。隔离结果保留独立口径。

同件正式 `sleep-expression-service-suite` 回放 72 域，退出 1：35,643 匹配、14,573 差异、374 忽略、16,862 异常；117 份通过、468 份零比较、5 域超时。分别对照 07:32 的 `row-publication-suite` 与直接前件 `data-branch-direct-metadata-suite`：两者均丢失 96 份原通过、229 份原有正式比较，首次正式比较均为 0。丢失集中于 `function`，其中 `func_sleep.sql` 的 tester 临时计数为 64/64、耗时 29.313 秒；随后在 `table_func_generate_series.test` 时达到域上限，整域正式报告缺失。原 96 份通过均有 tester 完成日志，正式结果仍保留为零比较。相对 07:32 唯一新增的正式通过文件是 `mo_cloud/information_schema.sql`，来自此前表约束修复；相对直接前件新增正式通过文件为 0。

`formal-attribution.exit=0` 逐条交叉验证了正式回放中 **7 份原件的 17 个源位置（含重复出现共 53 次比较）**由 `function is not implemented` 转为匹配：`ddl/alter.sql:499`、`join/spill.sql:15`、`pitr/pitr_basic.sql:166`、`security/password.sql:176,178,210,212,216,218`、`statement_query_type/statement_query_type_3.sql:39,74`、`task/sql_task.sql:46,53,68,113,115`、`view/system_view.sql:5`。两套 `delta-from-*/product-fixes-verified.json` 单列继承的八处产品修复和仍未归因的候选变化；从原件、严格比较报告和定向回放核对这些位置。

同件以六秒 JDBC 和 90 秒域预算独占跑完整函数域，耗时 **87.558 秒**，产生全部 231 份正式原报告（10,837 匹配、3,835 差异、225 忽略、1 异常，回放退出 1）。逐文件对账审计退出 0：对两套基线均恢复 229 份原比较和 96 份原通过；`func_sleep.sql` 仍 64/64。独占的 `func_aggr_count.test` 从 14.734 秒降到 10.550 秒，`mo_ctl_merge` 与 `mo_ctl_manifest` 的额外耗时仍可复现；大 `generate_series` 原件保留一次异常。独占报告保存在 `sleep-service-function-serial/`，未填入 72 域汇总。

冻结制品 `make inventory`、`make check` 和 `git diff --check` 均退出 0：114 项 Python，2,021 项 Rust 通过（60 项忽略），Go race、vet 和版本检查均通过。`sleep-expression-service/complete.txt` 确认 `source.patch` 与复算补丁、冻结普通二进制与重建普通件及 suite 留存件逐字节一致。正式汇总 SHA-256 为 `80446da3e3b9762e2c1022bd0b3b2226b9472d34329fa5b11e81c47afc05e68d`。

## 分组方差与标准差

普通候选 `0e12f918c3df55b5fde69bb149fae15fc213b7c45bd0aed5e094f1a0d2fc1756` 的有效源码补丁 SHA-256 为 `3cbea385ece9c982ac725d4a52e9a6bb0cd52be8ec7180db50ea91dcc40bde65`。证据见 `target/mo-regression/statistical-aggregate-service-v3/`。统计聚合在共用分组执行中保存计数、和与平方和；固定 MO arm64 的融合乘加和 Decimal128 转换经反汇编及线协议核对。旧候选因不识别函数报 1235，分组内误判为非聚合列时则报 20302。第一轮普通服务测试发现总体方差尾数有差；第二轮线协议值已对齐，普通服务仍发现新的持久视图进入了扩展绑定分支。当前候选在 CREATE VIEW 共用分类阶段明确拒绝新增的统计视图，保留原持久范围。

`lint`、`build`、普通网关 `green` 和六秒真实客户端 `wire-audit` 均退出 0。网关覆盖文本和二进制预处理、JOIN、HAVING、分组和错误；固定 MO 19 项对照覆盖值、字段类型、标度、NULL 与诊断。`targeted-audit.exit=0` 核对十份不变原件、预期、tester 和六秒严格比较。8 份出现匹配增量，确认 **189 个源位置 / 189 次比较**由未实现函数或错误的分组绑定转为匹配。`func_aggr_sample.sql` 从 0/9 转为 9/9；`func_aggr_std.test`、`func_aggr_var_pop.test` 和 `func_aggr_var_samp.test` 分别仍有 4、23、7 条差异。其余差异含有持久 BIT、窗口、位聚合和其他共同机制，逐语句见 `targeted-audit.json`。隔离结果保留独立口径。

正式串行套件的 `function` 域在 **89.088 秒**内产出全部 231 份报告：11,036 匹配、3,636 差异、225 忽略及 1 异常。`function-formal-coverage-audit.exit=0` 逐文件核对：上一份正式 SLEEP 报告缺失的 229 份比较及 96 份历史通过全部恢复；对照已有覆盖的 07:32/DIFF 基线，函数域首次比较和丢失的原通过都为 0。距 90 秒域预算剩余不到一秒。原 case/result、tester 和六秒比较口径保持。

正式 72 域退出 1：1,009 份原件中 **216 份通过、239 份零比较**；46,680 匹配、18,209 差异、599 忽略、16,862 异常。DML、乐观事务、optimizer、悲观事务四域仍超时。逐文件和固定输入审计见 `delta-*.{log,exit}` 与 `delta-from-*/`。相对 07:32，丢失原通过 **0**、首次正式比较 **0**；新增通过 `function/func_aggr.sql`、`function/func_aggr_sample.sql`、`function/func_sleep.sql` 和 `mo_cloud/information_schema.sql`。后两份继承此前的 SLEEP 及表约束修复。

相对 07:32 和 DIFF 正式报告，统计聚合均确认 **9 份原件、146 个源位置 / 146 次比较**改善；相对 SLEEP 正式报告，可直接核对 `distinct/distinct.sql` 的一处，其余函数域覆盖恢复单列。隔离补验 `func_aggr.sql` 从 8/11 到 11/11，对应正式第 12、13、19 行；`product-fixes-func-aggr-supplement.json` 保存相同语句、预期、旧诊断与新匹配的交叉证据。继承修复和仍未归因的匹配分别留在 `product-fixes-verified.json`。

同件 `make inventory`、`make check` 和 `git diff --check` 均退出 0。实际运行 114 项 Python、2,021 项 Rust（60 项条件忽略），Go race、vet、普通构建及版本检查通过。`statistical-aggregate-service-v3/complete.txt` 证实有效源码补丁、普通重建和正式套件留存制品逐字节一致。正式汇总 SHA-256 为 `2ac9012da6938de3c8a2745bd837d881507689bfa7705a661c09372c34ca5799`。

## JSON 构造字段字符集

普通候选 `d1398148b0f2977316cc1e6f4c94d9880ae24cffbc9132b1bbe1255023cb25fa` 的有效源码补丁 SHA-256 为 `4fd4e3a371fa0534cf565833707c94c63043b1be16d0401ece6c50b1f19438bb`。证据见 `target/mo-regression/json-constructor-collation-service/`。构造表达式在普通投影、JOIN 和派生关系共用 JSON 字段元数据；网关保持原字段类型和宽度，将构造字段的字符集与固定 MO 对齐。普通 JSON 列维持原有映射。真实 Go MySQL 文本、预处理、二进制结果及六秒客户端探针均退出 0。

`targeted-audit.exit=0` 确认五份不变原件的 **51 个源位置 / 51 次比较**只因构造字段宽度恢复而匹配：`func_json_array.sql` 11 处、`func_json_array2.test` 15 处、`func_json_object.sql` 10 处、`func_json_object2.test` 14 处、`func_arrayagg.sql` 1 处。五份仍存在独立差异，完整定向计数和逐句前件见 `targeted-audit.json`。同件正式函数域在 **87.563 秒**内产出全部 231 份原件报告（11,087 匹配、3,585 差异、225 忽略、1 异常）。正式 `error.txt` 相对统计候选及 07:32 基线均确认 51 个旧宽度差异消失；另两处 DECIMAL 转 JSON 的字段宽度已一致，值尾零仍不同，继续计失败。见 `function-early-discrepancies.log`。

正式 72 域退出 1：**216 份通过、239 份零比较、4 域超时**，46,730 匹配、18,158 差异、599 忽略、16,863 异常。与 07:32 及直接统计候选相比，丢失原通过和首次正式比较均为 **0**。`formal-attribution.exit=0` 对两套基线分别确认 **51 处正式产品修复**；五份仍失败，隔离报告未拼入。与 07:32 相比，新增通过仍为 `function/{func_aggr.sql,func_aggr_sample.sql,func_sleep.sql}` 和 `mo_cloud/information_schema.sql`，均由前批产生。直接前件之外唯一计数变化是 `fulltext/fulltext.sql:450` 的 30 万行 INSERT 过六秒客户端上限，由匹配转为异常，仍计正式差异并单独跟踪。两基线审计均退出 0，核对 72 个报告和固定原件、预期、资源、测试器。正式 `summary.json` SHA-256 `1313b7e213f5bb63b4724f3fce5ed5cae3c60d2afbf308f7717be17666a11022`。

同件 `make inventory`、`make check` 和 `git diff --check` 均退出 0。114 项 Python、2,021 项 Rust 通过（60 项条件忽略），Go race、vet 和版本检查通过。`json-constructor-collation-service/complete.txt` 确认有效源码补丁、重建普通二进制和正式套件留存件与冻结副本逐字节一致。

## 可执行版本注释

普通候选 `c6a502c4c3f2a98e14fcb072409d12d2a0f72a396e0647cf2ec64c4d526f7f1e`、有效源码补丁 `4b1c581283365c6f7caeea36c3dab4473d8ad414db6059e05c8b1a70cbe7c84e`。`target/mo-regression/executable-comment-service/` 的格式、清单、Clippy、构建、真实 MySQL 网关和定向审计均退出 0。四份固定原件比修前新增九条匹配：`ddl/mysql_ddl_1.sql:12,48,49`，`ddl/mysql_ddl_3.sql:11`，`ddl/mysql_ddl_4.sql:8,46,91,130`，`table/create_pub_table.sql:5`。四份原件仍保留原预期和比较规则。

丢失的一条原匹配是 `ddl/mysql_ddl_3.sql:231`。旧版忽略注释中 `PARTITION BY RANGE`，成功建了无分区的表，后续第 232 行的 `SHOW CREATE TABLE` 已因缺分区定义而失败。候选明确拒绝未支持的持久定义，后续仍失败且表未创建。两处均保留在官方结果中；真实分区定义与恢复依赖持久方案批准。

首轮正式 72 域退出 1：**116 份通过、468 份零比较、5 域超时**，35,645 匹配、14,568 差异、374 忽略、16,865 异常。`executable-comment-suite/summary.json` SHA-256 `04b431350879a4a6218f17417cd9cba8849d8276a3f1ae92a5f258e811c11af7`。两份 `delta-from-*` 审计都通过，逐域核对了制品和固定原件、预期、资源、测试器、六秒 JDBC 与严格元数据。相对 07:32 失去 **97** 份原通过，相对直接 JSON 前件失去 **100** 份；分别为函数域 96、99 份，以及两基线共有的 `tenxcloud_xx/tenxcloudtest.sql`。两基线都丢失函数域 229 份正式比较，首次比较为零；`mo_cloud/information_schema.sql` 是相对 07:32 唯一新增通过，沿用表约束批次修复。

`tenxcloudtest.sql:7` 是确认的产品回归：展开 `/*!40001 SQL_NO_CACHE */` 后解析器把修饰词当成列。固定 MO 线协议验证了直接修饰词、与 `DISTINCT` 同用、嵌套查询和引用边界；`sql-no-cache-gateway-red.exit=1` 在候选真实网关路径复现该错误。`ddl/table_partition.test:124,157` 的两条注释内 `SET` 也在正式报告由失败转为匹配，总计 11 个直接版本注释修复位置。`hint/hint.sql` 的四条变化依赖前置语句和表状态，另列为级联，`disttae` 的百万行 INSERT 和 `window/window.sql:1129` 的自读 INSERT 存在六秒超时，均不计产品修复。

函数域 90 秒到期时只完成 168 份、缺正式报告；相同的 168 份在 JSON 前件合计 44.032 秒、本件 81.703 秒，`func_aggr_count.test` 从 10.060 增至 23.080 秒且比较计数相同。见 `function-wall-time.json`。同机首跑期间另有整仓编译。首轮结果保留，隔离补跑不拼入正式结果。

同一普通件在已知编译和测试结束后按原 90 秒预算串行复跑 `function`，在 `table_func_generate_series.test` 达到时限（90.422 秒，tester 143），留下 224 份逐件完成日志，仍缺正式原报告。与首跑重叠的 168 份从 81.703 秒降至 53.912 秒；`func_sleep.sql` 完成 64/64，耗时 29.401 秒。`executable-comment-function-serial-audit.json` 核对 07:32 的 **96/96**、直接 JSON 前件的 **99/99** 原通过均有逐件完成事件，逐件计数与各自基线一致。这些是诊断证据；90 秒覆盖缺口仍成立。另以 120 秒域预算诊断完整报告，六秒 JDBC、固定原件和比较规则保持。`executable-comment-function-diagnostic-120s/` 在 **90.516 秒**完成 231 份原件，11,087 匹配、3,585 差异、225 忽略、1 异常，无 runner 基础设施错误。审计退出 0：两基线分别恢复 96/96 和 99/99 份原通过，计数逐份一致；均恢复 229 份已有比较，首次比较 0。相对直接 JSON 前件，成功记录逐字节一致，失败源位置无新增或移除。证据支持函数域原通过项的正式丢失来自 90 秒运行超时；正式覆盖仍待下一候选重验。逐件计数和原报告摘要见 `executable-comment-function-diagnostic-120s-audit.json`；正式 72 域汇总仍为 116／468／5。

`make inventory`、`make check` 和 `git diff --check` 均退出 0。整仓包含 114 项 Python、2,021 项 Rust 通过／60 项条件忽略、Go race/vet，以及 RESTORE 插桩特性编译。`complete.txt` 核对有效源码差异、重建普通件和正式回放留存件均与各自冻件逐字节一致。

后续普通 `09ee6a39fb6f65bad7faf086e1594124b250d252e504910b1e6fdeb347a47a75` 的源码补丁 SHA-256 为 `8f15c4e25eae4a82f834e746ac7a0b675e48206af2d2768fb7daef3d1997c5c1`。共享活跃查询解析消费 `SELECT` 选项中的 `SQL_NO_CACHE`。四项真实网关测试通过，覆盖原缺陷、直接及重复修饰词、`DISTINCT`、嵌套、引用同名列、绑定参数、非法位置及连接复用。同件固定 `tenxcloud_xx/tenxcloudtest.sql` 从版本注释首轮 5/6 恢复到 **6/6**，第 7 行从找不到 `SQL_NO_CACHE` 列变为严格匹配。渲染、执行和持久语句的其他 SELECT 选项维持现有支持范围。证据在 `executable-comment-select-options/` 和 `executable-comment-select-options-tenxcloud/`。

## 当前签收状态

两个第 5 节门禁都未通过。共享热行读取和独立写入、查询、事务差异，见[缺口账本](../../docs/full-capability-gaps.md#2026-12-10--主干回放的领域超时与身份阻塞)。
