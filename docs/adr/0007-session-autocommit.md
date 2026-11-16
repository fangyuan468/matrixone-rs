# ADR 0007：会话自动提交与隐式事务

- 日期：2026-11-10
- 状态：本地 alpha 已实现；仅覆盖单写者已实现 SQL 子集，完整 MO 事务能力未完成。

在隔离的 MO 4.2.8 镜像上，用全新数据库、两条 Connector/J 8.0.15 连接及合成
数据验证：`SET autocommit` 在已有事务中执行时先提交该事务，包括值不变的重复
设置；关闭自动提交后 SELECT 开启隐式事务，COMMIT/ROLLBACK 结束当前事务但不
恢复自动提交；事务中的建表和写入可一并回滚；断连回滚。隐式或显式事务进行中
再次 BEGIN 会提交旧事务并开启新事务。关闭自动提交后 USE 也开启事务。镜像与
固定的 MO 源码提交是否同版未验证。

Rust Session 持有会话级开关和当前 redb 事务。初始开启；关闭时实际执行受支持
的查询或写入才开启事务，prepare 不开启事务。2026-11-16 起隐式与显式事务先持有
稳定只读快照，首次真实持久写才取得现有单写者许可；并发收尾后的升级返回 20619，
活跃写者仍返回 1205，详见 [ADR 0124](0124-read-snapshot-first-write-upgrade.md)。
这不是完整 MO 并发能力。关闭会话、取消后的资源释放及存储致命错误沿用已有规则。`SET` 必须在设置前
提交既有事务，失败时不得谎报设置成功。测试读取本会话和 global 值、跨连接
可见性、重复设置、回滚、断连、重启、参数错误和失败事务。

仅支持会话的单项 `autocommit=0/1/OFF/ON/FALSE/TRUE/DEFAULT/NULL` 及
已验证的字符串值；不支持 GLOBAL 写入、多项 SET、表达式赋值或预处理 SET。
其他变量保持原有行为。隐式事务中的 CREATE DATABASE/CREATE TABLE/DROP TABLE
使用同一 redb 事务。`DROP DATABASE` 先在 16 MiB/10 万行预算内收集全部删除键
并检查取消，再一次性应用到当前事务；收集阶段失败不会部分删除，开始应用后不
再响应取消，存储错误沿已有 fatal 路径中止事务并停用引擎。多表总扫描超过预算
时会显式报资源错误，与之前逐表预算不同。隔离参考实例验证事务内删库可回滚：
删除当前库会立即清空会话当前库，即便事务随后回滚也不会恢复该会话选择；重新
USE 后能读到恢复的表。此时参考实例的 DATABASE() 是空字符串而非 NULL，其直接
投影使用 VARCHAR/charset 33。自动提交开启时的显式事务内
DDL 仍沿用拒绝规则。尚不支持完整 MO 隔离级别、多写者、事务超时和锁策略。
本轮测试覆盖删库预算失败后的事务原子性，尚未注入扫描过程中的并发取消。

新增 reply.autocommit，ABI minor 由 1.5 升至 1.6，能力位不变。Go 要求新 ABI，
根据内核返回的状态设置 OK/EOF 的 AUTOCOMMIT 和 IN_TRANS 标志；Go 不解析 SQL
或维护事务语义。C 布局、值类型、磁盘格式及释放规则不变。参考镜像在事务中
重复 `SET autocommit=0` 的那条 OK 包会短暂报告 AUTOCOMMIT 标志，而实际变量
仍为 0；本次返回实际会话状态，该报文差异需要后续结合更多真实客户端评估。

同一参考实例对直接投影的 `@@autocommit`、`@@session.autocommit` 和
`@@global.autocommit` 返回 BLOB/charset 33/length 0/flags 0，Connector/J 将其
识别为 VARCHAR、precision 0；session 形式默认列名去掉 session 前缀，显式别名
保留。文本与 prepared 实际执行结果均如此。表达式内部仍按整数计算。内核给直接
变量投影增加语义列类型 `system_bool`，值保持整数，Go 对该列用长度编码的 `0/1`
生成文本和二进制行；同属 ABI 1.6。其他系统变量及表达式元数据不在此结论范围。

默认 Connector/J 执行 SQL 前还读取 `@@session.transaction_read_only`；本地不支持
只读事务且写入始终启用，因此如实返回 0。固定 MO 源码同时有默认 0 的
`transaction_read_only` 和 `tx_read_only`；这两个变量只支持读取，事务只读设置仍
明确拒绝。隔离参考实例中这两个变量的直接投影也使用相同 BLOB wire 类型和会话
列名规范化，因此复用 `system_bool`，不改变表达式中的整数语义。
