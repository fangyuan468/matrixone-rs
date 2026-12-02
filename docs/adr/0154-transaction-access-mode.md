# ADR 0154：单次事务的 READ ONLY / READ WRITE 访问模式

- 日期：2026-11-19
- 状态：Confirmed

## 固定 MO 依据与目标

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/parsers/tree/txn.go` 定义 `ReadWriteMode`，`pkg/sql/plan/build_transation.go` 将其映射为 `TransationBegin_READ_ONLY/READ_WRITE`。但 `pkg/frontend/mysql_cmd_executor.go::executeStmtWithWorkspace` 只向 `FeTxnOption` 传递 byBegin/byCommit/byRollback，`pkg/frontend/txn.go::createTxnOpUnsafe` 也只向 txn client 传递 BEGIN 与 autocommit；固定源码没有访问模式的执行消费者。Matrixflow `moi/pkg/components/database/sqlsource/sql_source.go` 在只读事务开始时真实发出 `START TRANSACTION READ ONLY`，因此本块不能只接受语法，必须把访问模式绑定到当前事务并明确记录与固定 MO 参考行为的差异。

## 2026-12-02 决策修订：MO 4.2.8 事务访问模式

固定 4.2.8 容器再次确认 `SET TRANSACTION READ ONLY`、`START TRANSACTION READ ONLY` 和 `SET SESSION transaction_read_only=1` 后可写；最后一项回读为 1。依用户决策，对事务访问模式不再执行下文历史 1792 拒绝：提交保留写入，回滚撤销，session 变量独立于事务生命周期。账号授权和表级写权限仍按原规则检查。`tx_read_only` 联动尚待差分，不因此推断。以下旧决策和验证结果保留历史记录，冲突处以本修订为准；实际实现与验收状态见 CHANGELOG 和兼容矩阵。

## 决策

`sql.rs` 将无修饰 BEGIN/START TRANSACTION 归一为 READ WRITE，并接受零或一个 `READ ONLY` / `READ WRITE` 访问模式；同一 AST 下的 BEGIN 与 START TRANSACTION 共用此路径。多个访问模式、访问模式与 isolation mode 混合、SQLite modifier 及事务 PREPARE 继续明确拒绝。隔离级别仍由既有 `transaction_isolation` 会话变量控制，不在本块新增 START TRANSACTION isolation 语法。

`Session.transaction_read_only` 只属于当前事务。显式 READ ONLY 在快照建立成功后设置，普通 BEGIN、READ WRITE、autocommit=0 的隐式事务及语句级锁定读使用可写模式。COMMIT、ROLLBACK、SET autocommit 引起的结束和嵌套 BEGIN 都先清理旧模式；嵌套 BEGIN 保留既有先提交旧事务再建立新事务的行为。`SET [GLOBAL|SESSION] TRANSACTION` 继续遵循 ADR 0125 的固定 MO 形状检查，不修改会话默认，`transaction_read_only` / `tx_read_only` 变量也不因 START TRANSACTION 被永久改写。

所有现有持久表 DDL/DML 在首次写升级前经过 `ensure_write_transaction`，只读事务在此统一返回 MySQL 1792、SQLSTATE 25006、`Cannot execute statement in a READ ONLY transaction.`。`SELECT ... FOR UPDATE` 在 `ensure_select_lock` 取得写许可前经过同一检查，因此拒绝错误不会占用写者、推进写纪元或结束快照。普通 SELECT 继续使用原 RC/RR 快照；READ WRITE 不改变既有写入、冲突或提交语义。错误是非 fatal，调用方可继续读取、COMMIT 或 ROLLBACK，后续新事务恢复写能力。

本块没有新增依赖、存储字段、持久格式、wire 状态位、ABI 或 spill；最大格式 v69、ABI 14、feature bits 31 不变。它不提供分布式只读事务、只读副本、账户/角色管理语句的新事务语义、完整 SET TRANSACTION 默认访问模式或新隔离级别。

## 固定 MO 实测差异

Confirmed：使用固定 MO 源码构建的独立参考程序 SHA256 `dd0e0b52ca36ab6ccd8a2cdba6313136066385c0c80a0d2e933deaee5d87b771`，在 `/tmp/stage85-mo-ref` 的空数据目录和 `127.0.0.1:16085` 上运行探针。`START TRANSACTION READ ONLY` 后，三个事务只读变量均返回 0；INSERT、UPDATE、DELETE、SELECT FOR UPDATE 和 CREATE TABLE 都实际执行，错误检查没有出现只读拒绝。随后 COMMIT 后的同主键 INSERT 返回既有 1062，证明事务内的 id=2 已提交；READ WRITE、嵌套 READ ONLY → READ WRITE 和 ROLLBACK 后的写入也成功。探针客户端使用 `--force` 继续执行并保存完整输出，其 exit 0 不代表所有语句成功。

这确认固定 revision 在该独立配置中只接受访问模式语法，没有执行只读约束。本块按 Matrixflow 已定位的真实调用实现 1792/25006，属于明确登记的对外语义差异，不声称与固定 MO 此处逐字一致。参考服务已停止，16085 无监听；未连接或修改 6001、既有 MO 容器及数据。构建日志、独立配置、探针、完整输出、参考程序哈希、固定源码状态和端口关闭证据保存在 `target/stage85-verification/mo-reference/`。

## 2026-11-20 SAVEPOINT 补充

固定 MO `pkg/frontend/mysql_cmd_executor.go:2943-2947` 对 `SAVEPOINT` 与 `RELEASE SAVEPOINT` 返回成功空操作，并明确拒绝 `ROLLBACK TO SAVEPOINT`。GORM `CreateInBatches` 在真实 worker 元数据事务中使用前两个命令，因此 Rust 复用现有事务命令分派实现相同合同；它们本身不在 autocommit=0 时创建隐式事务，PREPARE 仍拒绝事务命令。`ROLLBACK TO SAVEPOINT` 返回 1235，避免伪造不存在的部分回滚；完整 ROLLBACK 继续撤销当前事务全部未提交写入。该补充不新增持久事实、存储格式、ABI、依赖或事务隔离级别，Go 真实驱动与 Rust 事务测试覆盖 GORM 保存点提交及完整回滚边界。

## 验证要求

集中测试覆盖 MOI 原语句、持久 INSERT/UPDATE/DELETE/DDL 拒绝、SELECT FOR UPDATE 拒绝、错误后的可读性、嵌套 BEGIN、READ WRITE、COMMIT/ROLLBACK 和 autocommit=0 复位，以及 RC 逐语句新快照与 RR 稳定快照。交付前使用独立空数据目录和非 6001 端口实测固定 MO 参考行为，保留构建、配置、探针及关闭证据，不连接既有 MO 服务。

最终使用同一冻结 `bin/mors` 串行回放 `set/set_transaction.sql`、`pessimistic_transaction/atomicity.sql` 和 `pessimistic_transaction/transaction_enhance.sql`，逐行核对新增/丢失成功、错误行与共同错误块。命令、退出状态、哈希、参考差异和未运行门禁登记到 `CHANGELOG.md`、`docs/compatibility.md`、`docs/mo-regression.md` 与机器审计。

## 交付验证结果

Confirmed：最终 12 个 Rust 目标 182 通过、0 失败、2 个条件忽略；全目标 Clippy、make build、18 项脚本单测、fmt/gofmt、inventory 和 diff check 均 exit 0。冻结候选 SHA256 `435214e624beee59ea194b97456a1ddb1268624644868d28392f8883eb8694ac`，真实 MySQL 探针得到两次 1792/25006，最终行 `1/11、3/30、4/40、5/50`，16086 已关闭。

三份官方文件在同一冻结程序上串行回放：set_transaction 为 4/0/0/0，atomicity 为 197/13/12/0，transaction_enhance 为 279/34/0/0。新增/丢失成功、新增错误行和共同错误块变化均为 0，27+27 个证据产物哈希及输入哈希已复核。未运行聚合 make check、1009、workspace 全量测试、全量 Go race/vet 或 make experiments；限制和完整证据见机器审计 `compatibility/results/2026-11-19-transaction-access-mode-final-audit-macos-arm64.json`。
