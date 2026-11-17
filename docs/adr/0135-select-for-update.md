# ADR 0135：单写者事务中的 SELECT FOR UPDATE 锁定读

- 日期：2026-11-18
- 状态：Confirmed（有界单机共同机制；同一最终候选的集中验收见 `docs/mo-regression.md` 的 2026-11-18 记录及机器审计）。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/sql/plan/query_builder.go::bindSelect/collectLockTargets` 在外层查询过滤后的行树上收集表扫描锁目标，JOIN 可以包含多个目标，LIMIT 前的锁节点位置有独立处理，UNION 锁定读由 `buildUnion` 拒绝。`pkg/sql/colexec/lockop/lock_op.go::Call/performLock` 在悲观事务中获取排他锁并处理冲突，锁生命周期属于当前事务。`pkg/sql/plan/base_binder.go::baseBindSubquery` 不向外层子查询继承 FOR UPDATE，子查询自行指定锁子句是另一种情况。

Rust 已有稳定快照、首次写升级、RC 单写者等待、取消和超时，但 SQL 规范化没有把 `Query.locks` 纳入支持形状，`SELECT ... FOR UPDATE` 因额外子句被拒绝。仅放行 AST 会没有锁持有期；直接复用首次写升级又会把读取改成 `View::Write`，使外层行扫描与嵌套子查询同时打开 redb 行表时产生句柄冲突。

## 决策

`sql.rs` 只接受最外层一个裸 `FOR UPDATE`，并把它写入规范化 SQL 做 AST 往返校验。普通单表、已有 JOIN、派生表、视图、聚合、外层 EXISTS/IN/标量子查询、ORDER BY/LIMIT 和 SQL/二进制 PREPARE 复用现有 SELECT 执行器。UNION 锁定读、FOR SHARE、FOR UPDATE OF、NOWAIT、SKIP LOCKED、嵌套查询或 DML 子查询中的锁子句明确拒绝。通用 WITH SELECT 保持既有未支持边界。无来源的 DUAL 查询没有锁目标，不取得写许可。

会话新增 `ensure_select_lock`：通过现有 `write_with_policy` 取得唯一写许可后保留 `Transaction::Snapshot`，不把锁定读改成写事务。SI 保留立即 1205 与写纪元 20619 检查；RC 使用既有 `lock_wait_timeout`、取消和 Condvar 等待，取得许可后重新建立最新已提交读快照。许可由 `Session.permit` 持有，普通快照读和嵌套子查询继续使用 `View::Read`，因此不会引入嵌套 redb 写表句柄。

后续第一条真实持久写由 `ensure_write_transaction` 检查已持有许可，直接创建 redb 写事务并升级为 `View::Write`，不再次等待或创建第二个许可。锁定期内没有其他本地持久写者可以推进写纪元；目录、行、索引和事务提交规则不变。

自动提交且当前无事务的锁定读创建语句级快照和许可，在查询成功或错误后统一回滚该空写侧状态并释放许可，返回 `in_transaction=false`。显式事务及 `autocommit=0` 的许可持有到 COMMIT、ROLLBACK、会话关闭或 fatal 清理。PREPARE 只验证语句形状和参数，不提前取锁；EXECUTE 才进入上述路径。

## 与 MO 的具体差别和边界

MO 使用计划锁节点、主键行锁、锁服务和事务锁 owner。Rust 以现有进程内唯一写许可保守覆盖整个锁定读事务；它会序列化本可并发的不同行或不同表写入，也会覆盖外层查询实际未读取的锁目标。本块接受的是当前单写者存储边界内的锁定读共同机制，不是细粒度行锁、多写者、锁等待图、死锁检测、持久事务 ID、分布式锁或完整事务隔离矩阵。

没有新增依赖、锁表、存储字段、存储格式、ABI 或 wire 变化；最大格式 v68，ABI 14，feature bits 31。内部 SELECT/JOIN 保持 4 MiB 物化预算，写集保持 16 MiB，无 spill。真实断电、满盘、跨进程 owner 切换和分布式恢复不在本块验收范围。

## 最终验收

同一冻结二进制 SHA256 `9c0f08ab84881bdb9df1c93de0bbc95a12b55abbe5a654bbd041601d72365369` 串行回放七份未改官方原文件。锁定读主文件为 **491 成功/114 失败/38 官方忽略/0 异常/0 未执行**，UPDATE 为 **168/0/17/0/0** 含官方忽略通过，SI/RC FLUSH、事务 PREPARE 和 edge 四份严格完整通过，UPDATE FROM 保留 17 条独立失败。UPDATE 相对第 65 块新增成功 1、旧成功丢失 0。最终 23 个 Rust 目标 **131 通过/0 失败/3 个旧 reader 条件忽略**，release build、扩大 Clippy、格式、18 项脚本单测、inventory 和 diff check 通过。主文件只完成 SI 回放；RC 全文件、完整行锁、多写者及分布式事务未验收。逐文件分类和未运行门禁见 [MO 回归记录](../mo-regression.md#2026-11-18-select-for-update-单写者锁定读) 与 [机器审计](../../compatibility/results/2026-11-18-select-for-update-final-audit-macos-arm64.json)。
