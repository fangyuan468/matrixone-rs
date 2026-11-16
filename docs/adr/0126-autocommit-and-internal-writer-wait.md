# ADR 0126：自动提交与服务内部写的统一有界等待

- 日期：2026-11-16
- 状态：有界单机机制已实现；官方验收以当日兼容性记录为准。

## 固定 MO 依据与问题

固定 MO `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 的 `pkg/frontend/mysql_cmd_executor.go::executeStmtWithWorkspace` 读取会话 autocommit，设置 `txnOpt.autoCommit` 并通过同一个事务 handler 创建语句事务。`pkg/sql/colexec/lockop/lock_op.go::doLock/lockWithRetry` 在悲观事务写路径申请并等待冲突锁，`pkg/lockservice/waiter_queue.go` 管理等待者与唤醒；`pkg/frontend/variables.go` 将 `lock_wait_timeout` 定义为 1–31536000 秒、默认 31536000 秒。

ADR 0125 已让显式 RC 的首次持久写升级等待活跃写者。自动提交 SQL 和服务内部账号、角色、权限等目录写仍直接调用立即冲突入口，因此同类写在 RC 服务中仍返回 1205。

## 决策

`Engine::write_with_policy` 集中选择写策略：RC 调用既有 `write_wait`，SI 调用 `write_nowait`。等待继续复用 ADR 0125 的 `Mutex + Condvar`、10 ms 上限的取消/停止轮询和 redb 4.5.0 唯一写事务；立即路径保留原 1205 诊断。

自动提交持久写使用当前会话的隔离、取消标记和 `lock_wait_timeout`。显式事务首次写升级也转入同一入口，行为保持不变。`Engine::write()` 服务内部写使用服务默认隔离、默认超时和不可由客户端取消的标记；引擎停止仍由等待循环检查。`Engine::open` 的服务默认保持 Snapshot，RC 服务由既有 `--transaction-isolation` 配置选择。

等待只覆盖获取全局写许可之前的冲突。取得许可后的目录、行绑定、约束检查和原子提交继续复用现有 owner。无新增依赖、ABI、wire、spill 或存储格式变化，最大格式 v67，ABI 14，feature bits 31。

## 与 MO 的具体差别及演进边界

MO 在事务工作区和锁服务中以行、表或范围锁协调多个写者；本实现仍只有一个进程内 redb 写许可。不同主键的写不能并行提交，持有写许可的语句没有并发 COMMIT 时，等待者会持续到会话超时或被客户端取消。官方 tester 的 6000 ms socket timeout 可将该等待呈现为 `query interrupted`。

本块没有移植 MO 的锁表、锁 owner 图、等待队列、死锁检测、持久事务 ID、多写者工作区合并、时间戳水位或分布式提交协议。未来多写者需要在 `View::{Read,Write}` 下引入版本化行写与细粒度锁 owner；服务内部写的策略入口集中后，可由同一 owner 演进，分布式阶段仍须遵守 ADR 0122 的提交决策、故障和恢复门禁。
