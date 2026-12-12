# ADR 0125：读已提交语句快照与单写者等待

- 日期：2026-11-16
- 状态：有界单机机制已实现；官方验收以当日兼容性记录为准。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/txn/client/client.go::getTxnIsolation` 默认 RC，`pkg/cnservice/types.go` 按 optimistic/pessimistic 分别选择 SI/RC。`pkg/vm/engine/disttae/types.go::IncrStatementID/handleRCSnapshot` 在每条语句执行前调用 `advanceSnapshot`，注释明确要求看到最新已提交 Schema 和数据。`pkg/sql/colexec/lockop/lock_op.go::performLock` 在锁冲突后等待提交可读水位、推进 RC 快照并重新检查变化；SI 冲突走 20619。`pkg/lockservice/waiter_queue.go` 管理等待者，`pkg/frontend/variables.go` 将 `lock_wait_timeout` 定义为 1–31536000 秒、默认 31536000 秒。`pkg/frontend/self_handle.go` 对 `tree.SetTransaction` 只有 TODO，没有语义动作。

ADR 0124 的统一稳定快照保留了 optimistic/SI 行为，但不能表达 pessimistic/RC 的语句可见性；活跃写者仍使首次写升级立即返回 1205，等待后继续使用旧目录和行快照也不符合 MO RC。

## 决策

`TransactionIsolation::{ReadCommitted,Snapshot}` 是显式会话状态。`Engine::open` 和现有服务默认保持 Snapshot，以免隐式改变已验收调用；`mors serve --transaction-isolation READ-COMMITTED` 通过现有 `mors_call` 的 `engine_open` JSON 字段配置新会话，不改变 C ABI。`SET SESSION transaction_isolation` 与 `tx_isolation` 可在事务外选择 `READ-COMMITTED` 或 `REPEATABLE-READ`；其他级别及 GLOBAL 赋值明确拒绝。变量读取反映真实会话状态，不再固定报告 `SERIALIZABLE`。

RC 事务仍为 ADR 0124 的 `Snapshot` 或 `Write` 两态。每条命令在 Snapshot 状态重新读取写纪元并创建 redb `ReadTransaction`，目录和行因此共享该语句的新快照；Write 状态继续读取自己的未提交写入。首次持久写升级遇到活跃写者时，RC 在 `Mutex + Condvar` 上等待，按 10 ms 上限的间隔检查会话取消和引擎停止，最长等待会话 `lock_wait_timeout`。取得 redb 写事务即取得最新已提交快照，因此 RC 不按旧写纪元返回 20619；SI 保留立即 1205 和升级前写纪元变化的 20619。超时返回 MO 1205/HY000/`Lock wait timeout exceeded; try restarting transaction`，取消保留 1317/70100。

`Permit::drop` 先推进写纪元，再在与等待者相同的 gate 下释放写许可并通知。许可释放和获取之间不会丢失唤醒；取消或超时没有取得许可，原只读事务仍可读取或回滚。自动提交写、内部账号/权限写和 SI 升级继续使用既有的立即冲突路径。

`SET [GLOBAL|SESSION] TRANSACTION` 按固定 MO 仅解析 isolation/access-mode 列表并返回成功，不改变会话隔离或只读状态。它与上述真正生效的 `transaction_isolation` 会话变量是不同路径，不用一个语法冒充另一个语义。

## 普通重名建库的写者准入

固定 MO `pkg/sql/compile/ddl.go::CreateDatabase` 先按本次语句的租户目录检查库名，对已存在的普通建库返回 1007，再谈写锁。候选在无显式事务、正常执行且鉴权通过时，允许在已提交目录视图中提前返回同一错误。新名字继续经过既有写者准入，取得写者后重新核对租户、权限及当前目录，以覆盖先检查后并发创建的窗口。显式事务仍使用自己的目录视图。`IF NOT EXISTS` 的执行路径、目录写入和持久格式保持原样；该语法的成功结果及隐式权限单独验收。

## 与 MO 的具体差别及演进边界

本块复用 redb 4.5.0 的本地 COW 快照和单写事务，没有新增依赖、存储格式、wire 或 ABI 版本变化。MO 的 RC 在事务工作区、提交时间戳和 logtail 水位上推进；本实现只能替换尚未升级的本地只读快照，单写 redb 事务持有期间没有其他本地持久写者可提交，因此没有实现 MO 的多写者语句合并或 tombstone transfer。

等待者只有一个全局写许可资源，持有者不会在等待队列中再次申请该资源；本块没有行/表/范围锁、锁 owner 图、死锁检测、持久事务 ID、分布式时间戳、fencing 或恢复协议，不能宣称完整事务隔离与锁矩阵。未来多写者必须在 `View::{Read,Write}` 后引入细粒度版本和锁 owner；分布式阶段仍须遵守 ADR 0122 的提交决策、故障和恢复门禁。
