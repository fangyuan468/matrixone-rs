# 关系信息视图子集与原 case 验证

本功能在 `cj/full-case-attribution` 开发，尚未被主线集成。已验证代码提交为 `e84a8646743fe52bbefe12941cbda96b1a58c2e4`，基于本分支会话设置交接提交 `93e56dcb3be15f7d60183ce3a25a64aaae6dce7e`。它只实现 `information_schema.tables` 五列的当前租户只读投影，设计、MO 固定源码参考及实施前隔离实验见 [ADR 0084](adr/0084-information-schema-tables-slice.md)。[机器证据](../compatibility/results/2026-11-12-information-schema-tables-macos-arm64.json)记录逐文件输入、报告哈希、分类和成功记录变化。

## 范围与选择

已有[去重总账](mo-case-ledger.md)的首差标签只表明观察到的入口，不能把全部关系缺失都归为一个缺陷。此前对 167 份解析错误首差的拆分及受限文件边界见[会话设置说明](mo-session-settings.md#路径选择)；本轮没有重做该功能、类型存储或标量函数。MO 固定源码中的 `information_schema.tables` 确实由当前账号的关系目录派生，可以复用本项目已有的关系快照和扫描预算，无须伪造对象。

对总账对应的 1009 份原文件做文本搜索，至少 10 份出现直接引用 `information_schema.tables`（含反引号形式）；这是文本命中数，既不是首差数量，也不是本改动能使文件通过的数量。本轮只选其中 5 份验证，并守护总账里的 19 份已比较范围。其余文本命中 `mo_cloud/mo_cloud.sql`、`pessimistic_transaction/clone/clone.sql`、`pessimistic_transaction/create_table.sql`、`system_variable/lower_case_table_names.sql`、`tenant/privilege/operate_catalog.sql` 本轮未运行，不能记为通过。`system.statement_info` 需要真实语句记录及权限等语义，本轮没有创建空表来掩盖缺口。

支持列为 `table_catalog`、`table_schema`、`table_name`、`table_type`、`engine`；读取真实当前租户表和视图，随创建、删除及事务快照变化。仅列本程序实际实现的系统对象：MO 其他系统对象缺失时，目录结果仍不完整。普通有效用户可读取虚拟视图；历史物理同名库保留优先级及原权限。虚拟目标的精确或库级授权、完整列集、`SELECT *` 和完整描述明确拒绝。没有新增格式、依赖或 ABI；可持久创建引用该视图的用户视图，旧版本不认识新来源，降级能否使用 **Unverified**。固定源码版本 MO 的独立运行时差分、跨节点行为和完整输出元数据也未验证。

## 官方原文件与守护

2026-11-12 macOS arm64，MO 源码 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`；mo-tester `309a0ca650e0c55e90292767fd61e4976818d66d`，含既有 metadata 宽度补丁。每份原 case/result 的哈希均与总账一致；元数据比较开启并保留上游忽略。每文件使用独立临时引擎和测试器，`--jobs 1`、`127.0.0.1:55243`；未使用共享状态全量运行。

| 互斥文件类别 | 文件数 |
| --- | ---: |
| 完整通过 | 16 |
| 已比较部分匹配、含上游忽略 | 3 |
| 不一致 | 4 |
| 整文件上游忽略 | 0 |
| 异常 | 0 |
| 文件级未执行 | 0 |
| 预备/清理或其他基础设施错误 | 1 |

五份相关文件以前后同一原文件配对，数字为匹配/不一致/上游忽略/异常：

| 原文件 | 修改前 | 修改后 | 修改后文件分类 |
| --- | --- | --- | --- |
| `database/system_table.sql` | 9/31/1/0 | 11/29/1/0 | 不一致 |
| `ddl/drop_table_multiple_bvt.sql` | 22/25/0/0 | 24/23/0/0 | 不一致 |
| `ddl/drop_table_multiple.sql` | 76/54/0/0 | 76/54/0/0 | 不一致 |
| `metadata/information_schema.sql` | 0/2/0/0 | 0/2/0/0 | 清理基础设施错误 |
| `zz_accesscontrol/inner_object.sql` | 72/92/16/0 | 81/83/16/0 | 不一致 |

`metadata/information_schema.sql` 的两条语句实际均有不一致；其清理错误与语句不一致重叠，文件互斥分类按基础设施错误优先。官方测试器 `TestScript.setFileName` 以文件名作为测试库名，`Executor.dropTestDB` 在结束时尝试 `DROP DATABASE IF EXISTS information_schema`；新增虚拟系统库拒绝该删除，测试器记下清理错误。此现象不是整文件通过，也不是修改原 case 或测试器绕过清理的理由。该文件五列查询仍因实际系统对象不全及列元数据不一致而失败，另一条查询涉及尚未实现的连接和约束目录。

前后配对的 `success.txt` 按 SQL 记录多重集比较：新增 13 次、减少 0 次，其中包含目录查询、`USE` 和预期拒绝的删除语句；同一 SQL 可出现多次。这些只是测试器比较记录，不代表 13 个完整功能或新增通过文件。19 份守护中，16 份仍完整通过，另 3 份只在已比较范围匹配且含上游忽略；与上一阶段守护的成功 SQL 多重集比较，新增和减少均为 0，忽略数未增加。24 份合计 832 条记录中，603 匹配、191 不一致、38 上游忽略、0 异常；这些局部语句数不作为全量覆盖率，也不与总账相加。回归命令因不一致、忽略和清理错误以 1 退出。

本轮最终二进制 SHA-256 `0bd620b05bba7b0d070c4b03e80753156217765e71935f9006ca5604b390f5e4`；前对照二进制为上一阶段 `fc3bc4884c9789bbe0b620c8ddc25b212b9f0ed2a4dfcb1d61d0519df36598c0`。原始产物在本工作树 `target/mo-regression/cj-info-{before,verified}-20261112*`；若临时产物被清理，机器证据仍保留哈希和逐文件摘要，但需要保留原始产物才能逐条复核。

定向 Rust 测试 14 项通过；2 项旧读取器测试因未提供 v22/v32 二进制而忽略。内核 Clippy、`cargo fmt --all -- --check`、`make build`、`make inventory` 和 diff 空白检查通过。没有运行完整 `make check` 或全量 1009 份；未接触现有 MO 容器或数据。

## 主线集成边界

代码文件仅为 `crates/kernel/src/engine/{relation_catalog,role_inheritance,roles,view_query}.rs`、`crates/kernel/src/{storage,views}.rs` 和新测试 `crates/kernel/tests/information_schema_tables.rs`；另有 ADR、兼容矩阵、变更记录、代码清单及上述机器证据。未修改本轮禁止文件。代码提交是 `e84a8646743fe52bbefe12941cbda96b1a58c2e4`，该提交的内核代码用于上述构建和回归。

只读核对时主线已到 `b309b82`：相对本分支基线，上述六个实现文件没有改动，但主线的 `query.rs`、`schema.rs`、`engine.rs` 和类型路径已有变化；此观察不代表集成后已验证。主线已有 `0081-char-columns.md`，与本分支会话设置 ADR 编号 0081 冲突；主线亦有整数 ADR 0080，应与功能 A 协调编号。本功能的 0084 在该次核对时尚未被主线使用，集成时仍须再次检查。

待主线当前轮完成后，由主线串行决定接收总账、会话设置和本功能的顺序；会话设置与其编号冲突应先按实际主线代码和 ADR 编号人工合并，再接收本代码提交，合并 `CHANGELOG.md`、兼容矩阵和代码清单，避免覆盖主线并行变更。集成后应重新验证当前租户隔离、历史物理库权限、虚拟授权拒绝、重启、持久用户视图、标识符变更及扫描预算，串行复跑相关原文件和 19 份守护，再由主线按需执行全量守护。测试器系统库同名清理错误须单列处理，不能把它改判为通过；完整信息目录和未实现对象另行开发。
