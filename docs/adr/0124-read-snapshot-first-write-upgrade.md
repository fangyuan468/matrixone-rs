# ADR 0124：只读事务稳定快照与首次持久写升级

- 日期：2026-11-16
- 状态：有界单机机制已实现；验收证据见当日兼容性与官方回归记录。

> 后续 [ADR 0125](0125-read-committed-snapshot-and-writer-wait.md) 增加显式 RC 语句快照和 RC 写升级等待；本文末尾“未实现 RC 刷新、锁等待”只描述本块交付时的边界，SI 机制继续有效。

## 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/txn/client/client.go::doCreateTxn/determineTxnSnapshot` 在事务创建时确定快照，`pkg/txn/client/operator.go` 保存并提供 `SnapshotTS`；`pkg/sql/colexec/lockop/lock_op.go::performLock` 在写入路径获取锁并处理冲突。`pkg/common/moerr/error.go` 定义 `ErrTxnWWConflict=20619`，默认 SQLSTATE 为 `HY000`、消息为 `w-w conflict`。

原实现从 `BEGIN` 起持有 `WriteTransaction` 和进程内唯一写许可。只读事务因此阻止其他会话提交，官方 FLUSH 并发用例在另一会话 INSERT 处得到 1205。

## 决策

`Session.transaction` 改为 `Snapshot { tx, write_epoch }` 与 `Write(tx)` 两态。`BEGIN` 先读取进程内写纪元，再创建 redb `ReadTransaction`；这个顺序允许保守冲突，不允许漏掉并发收尾。目录和行读取都使用该快照，只读事务不持有 `Permit`，提交、回滚和断连只释放快照。

首次真实持久写才调用 `Engine.write()`。已有活跃写者时保留 1205；取得写者后发现写纪元变化则返回 20619，原快照仍可读取或回滚。`Permit::drop` 在释放写许可前推进纪元，提交、回滚和升级失败均按保守冲突处理。PREPARE 和会话私有临时表写不升级主库事务。持久写在 `EvalContext` 借用会话字段前完成目标分类与升级。

数据读取保持事务快照，Snapshot 状态下的每条命令另用最新提交快照检查 tenant/user/role 身份。删除账号后，旧只读快照不能延续已撤销身份。

## 与 MO 的具体差别及演进边界

### 2026-11-26 写 View 嵌套扫描句柄

redb 写事务同一时刻只允许打开一次物理 `rows_v1`，而所有 SQL 表共用该表。行式扫描的过滤和消费回调可能继续扫描同一事务视图；因此 redb 写 View 按最多 1024 行、约 1 MiB 的编码数据分批，关闭当前句柄后再执行过滤和回调，单行超过上限时单独处理。正反向以最后一个键的排他边界续扫，提前终止、取消和错误释放句柄。主键前缀查询遵守同一规则。读取仍来自原写事务，既有绑定、权限、读己之写和回滚保持不变，不另开提交快照、不改变格式或跨进程事务契约；Rocks 保留原路径。具体查询、双后端及故障边界见阶段交付记录。

本块复用成熟 redb 4.5.0 的本地 COW 读快照，没有新增库。MO 的分布式时间戳等待、事务元数据、锁表和重试状态机没有移植；进程内写纪元只检测本机写许可收尾，不是持久事务 ID、锁、fencing token 或全局提交水位。当前仍是单写者，未实现 MO RC 的后续语句刷新、锁等待、死锁处理、完整隔离矩阵或分布式事务。

未来多写者实现可在同一 `View::{Read,Write}` 边界后替换快照与冲突 owner；分布式阶段必须另引入稳定事务身份、读水位、锁 owner、持久提交决策与恢复协议。ADR 0122 的故障和演进门禁继续适用。
