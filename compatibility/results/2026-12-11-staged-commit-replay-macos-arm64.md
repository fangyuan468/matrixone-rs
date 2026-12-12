# 暂存事务 COMMIT 工作区：独立候选实测

macOS ARM64，基于 `main` 的 `36af55c0bb1504a5043765ad9bea36bb5b1f012d`。修前普通 `mors` SHA-256 `11adf666aed47f95b42e10ca414eec8cc0d283c9d252eb63f24f3d2f62fba57c`；候选普通 `mors` SHA-256 `c8936312a5668fa2faf47172bf82bac6f543593d7cb2c1939fc0e06f4309b8d5`；三文件有效源码补丁 SHA-256 `234516fe679cd21f486ddf471ffc1f2da6e31034300ad2303a56a266042817a8`。

| 每事务更新行数 | 修前 `main` | 候选第 1 轮 | 候选第 2 轮 |
| --- | --- | --- | --- |
| 30,000 | 提交（2.193 秒） | 提交（1.108 秒） | 提交（1.057 秒） |
| 38,000 | 1037（0.004 秒） | 提交（1.416 秒） | 提交（1.485 秒） |
| 45,000 | 1037（0.003 秒） | 1037（0.004 秒） | 1037（0.002 秒） |

每条 UPDATE 至多 5,000 行。候选两轮各启动独立临时服务，由两个真实 PyMySQL 连接通过 6 秒读时限验证。写连接在 COMMIT 前读到全部私有修改，读连接仍读到所有旧值；确认提交后，读连接验证全部 50,000 个唯一非空主键的计数、范围和逐值差异。遇 1037 时读者始终看到旧值，写者仍可读自己的私有修改，回滚后两连接均看到旧值。每轮进程在确认应答后被 `SIGKILL`，重开数据库验证全部已提交值和回滚后的完整旧值。存储层继续同步提交；进程强杀证据涵盖进程恢复。固定 MO `f964de9b…` 的隔离参考可成功提交三组。

原 32 MiB 单事务及 128 MiB 实例工作区上限保留。Rust 回归覆盖重放刚好有足额预算和缺一字节时的提交状态、锁持有与释放，另验工作区耗尽时仍能借用写集读取。固定 MO tester `309a0ca6…`、严格元数据、6 秒 JDBC、原用例及预期下，`dml/update/update_index.test` 148/148、`dml/update/update_workspace.sql` 45/45、`metadata` 34/34，修前和修后匹配项逐条一致；本独立候选的官方结论限于上述原文件。

`make restore-wire-crash` 退出 0，16 个 RESTORE 进程恢复子测试通过。`make check` 退出 0（Python 108，Rust 1,998 通过、60 条件忽略；Go race 与 vet 通过）。门禁后重建普通制品及有效代码补丁与冻结件逐字节一致。

原始日志、退出码和制品身份保存在 `target/staged-commit-release/`，官方前后原始报告位于 `target/mo-regression/staged-commit-release-{before,after}-*/`。

| 实测原日志 | SHA-256 |
| --- | --- |
| `main-before.log` | `d123696ad9a8de1c8b02edf13dc4e459528a74a1e8600aa400f9b2dee93d31d2` |
| `wire-after-1.log` | `47ab6515d318742dc6a9de429834414c4b682221179f2a988423a3ddf17b4358` |
| `wire-after-2.log` | `17e45e115bb0d3050ae5d7a9c0d1598707394d8ccae0c4022bfb70cd40a66c1e` |
| `restore-wire.log` | `1bd497f40d66b1579a70bb00b2380aaa395483465e746ce6079eef5b8d5d96c2` |
| `check.log` | `25156b9b283d909f23b37760150b2ec6be53215ce7276fc8334a42c770657561` |

GitHub Actions 的 macOS 与 Linux 作业因账户计费限制未启动（运行 `48740790158`）；托管检查未验证。独立复审无记录。
