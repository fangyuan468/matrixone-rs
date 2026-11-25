# ADR 0174：单机 RC 主键行锁候选

状态：有界候选已实现并经定向及 MySQL 协议验证，完整门禁尚未通过。本 ADR 修订 ADR 0125 和 0173 的单写许可边界，不声明完整 MO 行锁兼容。

固定参考是 MatrixOne `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`：`pkg/lockservice/lock.go` 的锁状态、`tryHold`、`canHold`、`closeTxn`，`pkg/lockservice/lock_table_local.go` 的 `addRowLockLocked`、`handleLockConflictLocked`、`unlock`，以及 `pkg/sql/colexec/lockop/lock_op.go` 和 `pkg/txn/client/operator.go::UpdateSnapshot` 的 RC 等待后快照推进。源码版权 Matrix Origin，Apache License 2.0，见该仓库 `LICENSE` 及各文件头。

阶段实现：Rocks 的 Engine 保守写入口先申请同一 owner 的 Exclusive，许可析构释放，原生写闸门仍在后。简单主键点操作使用同一 owner 的 Row；持有原生写许可后只允许即时申请新逻辑锁，冲突时返回锁等待错误，避免锁顺序死锁。

候选针对 Rocks SQL、RC 下普通持久表的单整数主键不带符号的单个数字字面量等值锁定读，以及同一锁域中无二级索引、外键及外键依赖且主键不变的点 UPDATE/DELETE，包括自动提交。锁键包含租户、库、schema ID 和已有规范化主键；事务 owner 持有锁至提交、回滚或释放。冲突等待可取消、有超时并按等待次序唤醒；取得锁后刷新 RC 只读快照并重验表身份，写入在取得原生单写许可后重新绑定。重建表导致身份变化时返回 1205，由调用方重试。原生写事务仍串行，不声称一般 DML 多写者并行。

范围、非点写、表生命周期、其他无法证明安全的副作用及内部账户写与这些锁互斥，不能先持原生写许可再等待行锁。SI 和 redb 沿用原有路径；取消、失败及丢弃释放对应资源。多持有者同时升级仍可能超时；死锁检测和分布式锁不在本阶段。现有 `make check` 和 `make inventory` 在已有依赖环处失败，尚未完成全量验收。
