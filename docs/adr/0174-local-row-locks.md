# ADR 0174：单机 RC 主键行锁候选

状态：有界候选已实现并经定向及 MySQL 协议验证，完整门禁尚未通过。本 ADR 修订 ADR 0125 和 0173 的单写许可边界，不声明完整 MO 行锁兼容。

固定参考是 MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`：`pkg/lockservice/lock.go` 的锁状态、`tryHold`、`canHold`、`closeTxn`，`pkg/lockservice/lock_table_local.go` 的 `addRowLockLocked`、`handleLockConflictLocked`、`unlock`，以及 `pkg/sql/colexec/lockop/lock_op.go` 和 `pkg/txn/client/operator.go::UpdateSnapshot` 的 RC 等待后快照推进。源码版权 Matrix Origin，Apache License 2.0，见该仓库 `LICENSE` 及各文件头。

阶段实现：Rocks 的 Engine 保守写入口先申请同一 owner 的 Exclusive，许可析构释放，原生写闸门仍在后。简单主键点操作使用同一 owner 的 Row；持有原生写许可后只允许即时申请新逻辑锁，冲突时返回锁等待错误，避免锁顺序死锁。

候选针对 Rocks SQL、RC 下普通持久表的单整数主键不带符号的单个数字字面量等值锁定读，以及同一锁域中无二级索引、外键及外键依赖且主键不变的点 UPDATE/DELETE，包括自动提交。锁键包含租户、库、schema ID 和已有规范化主键；事务 owner 持有锁至提交、回滚或释放。冲突等待可取消、有超时并按等待次序唤醒；取得锁后刷新 RC 只读快照并重验表身份，写入在取得原生单写许可后重新绑定。重建表导致身份变化时返回 1205，由调用方重试。原生写事务仍串行，不声称一般 DML 多写者并行。

范围、非点写、表生命周期、其他无法证明安全的副作用及内部账户写与这些锁互斥，不能先持原生写许可再等待行锁。SI 和 redb 沿用原有路径；取消、失败及丢弃释放对应资源。多持有者同时升级仍可能超时；死锁检测和分布式锁不在本阶段。现有 `make check` 和 `make inventory` 在已有依赖环处失败，尚未完成全量验收。

## 整数主键范围锁增量（待验收）

RC 下对可证明为同一普通持久表、单整数主键和非负且不超过 i64 最大值的整数字面量比较或 AND 交集，使用闭区间锁；严格不等式保守包含边界。单个数字字面量等值条件保留既有点锁分类。锁与点锁在同一租户、表身份和规范主键编码域内比较，重叠时等待，互不相交时可以同时持有；无法分类的表达式仍使用全局 Exclusive。等锁后重新绑定并校验表身份和锁范围。DDL、无法证明安全的索引及外键写入仍使用 Exclusive。既有原生写许可和提交次序不变；因此不同事务的物理写仍串行，本增量不声明通用多写者或大事务工作区。按 MO `lock.go::closeTxn` 的范围锁唤醒原则重新检查所有等待者，继续使用本地事务生命周期和取消、超时规则。

## 主键点写并发候选（部分验证）

参考 MO `lock_op.go::performLock`、`lock_table_local.go::acquireRowLockLocked` 以及 `disttae/txn.go::{WriteBatch,mergeTxnWorkspaceLocked,Commit}`：锁属于事务，工作区内写入对本事务可读，发布和历史次序需要统一。Rocks SQL RC 对无索引、外键、入向引用、自增、on-update 或向量字段的普通单整数主键字面量点 UPDATE/DELETE、单行普通 INSERT，且数据库不存在列块布局时，允许不同键取得 Engine 共享准入和各自 Rocks TransactionDB 写批；其他写和目录、分支、sequence、代引用更新继续排他。获取逻辑锁后按新快照重新校验锁与表身份；不安全语句从共享写升级前取得逻辑 Exclusive，再升级原生和 Engine 许可，冲突继续按既有超时与取消规则处理。原生写批读取叠加语句快照，RC 每条语句刷新；共享写期间缓存纪元保持不可缓存。`finish_history` 和同步 Rocks commit 在同一提交锁内执行，确保历史 CLOCK 随原子可见次序发布，PITR 记录 owner 不变。

真实 MySQL 两连接覆盖读己之写、外部不可见、提交及回滚，提交前后进程强杀后重开符合预期；定向测试覆盖唯一索引退回排他、历史顺序、缓存纪元及既有故障注入。该路径的原生写批没有事务总量上界，带索引并发、一般 LOAD 分段和统一发布、提交中的所有故障及真实断电仍未验收；官方多数相关原文件尚未通过，完整项目门禁由协调者执行。
