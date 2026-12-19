# ADR 0201 持久列存 ID 号段复用

- 日期为 2026-12-19。
- 基线为 `2bf1b2da24861900715d9128d6a1aca811545f23`。诊断报告及修正见分支 `b06-commit-latency-diagnosis` 的 `323514df395c9e73e6083da5c4c6e16c0cf556cf`，报告路径为 `docs/benchmarks/b06-commit-latency-diagnosis.md`。
- 沿用格式 91 及原有计数键和编码。继续遵守 [ADR 0184](0184-distributed-readiness-prerequisites.md) 的同步提交与自治预留约束。

## 设计依据

32 连接独立 INSERT 的最慢 1% 主要等 `column_aux`。单连接每条语句同步推进一次行 ID、一次事务 ID，再同步提交业务。维持现状的优势是没有余段和缓存状态，代价是每个小请求都承担高水位同步。加独立发号锁仍须和辅助写失败状态建立同一个线性化顺序，补段还需经过辅助同步。先用现有 mutex 管理全部窗口状态和未知标志，命中只做内存计数，减少共享临界区内的 I/O。需要拆锁时以实测等待再评估。

固定 MatrixOne 的 `Allocate` 在事务内锁定并推进用户自增 offset，`allocateLocked` 拿到结果后调用 `applyAllocateLocked` 将可用范围纳入缓存。mors 采用先持久化预留再发号的顺序。适用范围是单库内部身份，MO 的用户自增、异步补段和多 CN 协议各有自己的契约。 [MO 持久分配](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/incrservice/store_sql.go#L96-L181) · [MO 范围缓存](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/incrservice/column_cache.go#L382-L426)

固定 DuckDB 在事务锁下从内存计数器为活跃事务发号，提交走独立的 WAL `SyncUpTo` 耐久路径。mors 的事务 ID 会成为私有对象 owner 和持久发布结果键。复用旧结果键会使 `prepare_columns_many` 返回原结果并跳过新写入，所以仍须先同步推进高水位。提交的可见顺序由 watermark 产生的 `commit_seq` 决定。 [DuckDB 发号](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L83-L109) · [DuckDB 同步](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L583-L610) · [发布](../../crates/kernel/src/storage/column_engine/mvcc.rs)

## 分配与故障边界

每库给行 ID 和事务 ID 各保留至多 31 个未发放 ID。普通申请返回精确数量和连续区间，补段同步申请 `max(count, 32)`，上界不足时回退 `count`。大申请全额授出。显式扩大 `preferred` 的调用仍走原高水位规则，将整段交给既有调用方独占消费。成功切换到更高的区间后丢弃原余段，保持共享分配入口每次授出更高的区间。已有独占批量窗口可能晚于较新分配消费，连续性约束落在每次授出的区间。块和代际 ID 沿用原策略。无跨段拼接。用已消费上界保存游标，允许最后一个 ID 为 `u64::MAX`。

`reserve_column_ids_in` 将精确申请传为同值的 `count` 与 `preferred`。`reserve_column_id_range` 将种类和上下限传给 `column_reserve_ids_up_to`，在原处把耗尽映射为资源错误。原计数器初始化、回退和同步仍在底层。 [入口与映射](../../crates/kernel/src/object_ids.rs) · [高水位同步](../../crates/kernel/src/rocks/column_space.rs)

- 普通 INSERT、CTAS 和暂存重放申请行 ID。`stage_assigned_column_rows` 获取连续区间，隐藏键直接消费区间中的行 ID。批量导入的 `IdWindow` 分别消费独占行和块范围。 [写入](../../crates/kernel/src/write.rs) · [批量导入](../../crates/kernel/src/storage/column_engine/bulk_load.rs)
- SQL 提交和 RESTORE 在发布前申请事务 ID。临时表及历史应用也通过共享分配入口。发布时记录独立的 `commit_seq`，已授出 ID 在业务回滚和保存点回滚后仍占用。 [提交与 RESTORE](../../crates/kernel/src/engine.rs) · [临时表](../../crates/kernel/src/engine/temporary.rs) · [历史应用](../../crates/kernel/src/rocks/history.rs)
- 私有溢写用 `column_reserve_ids(2, 1)` 为 `writes.owner` 赋值，通过同一个底层函数和互斥锁消费事务窗口，避免与持久发布结果复用身份。 [私有片段](../../crates/kernel/src/rocks.rs)

辅助互斥同时保护既有未知标志。命中先检查该标志。高水位同步前失败或写后结果未知都保留封锁，同实例拒绝继续从任一窗口发号。私有暂存、清理失败通过同一标志封锁。先确认同步，再更新共享窗口。重开以原磁盘高水位为起点，已有授出范围和此前预留的余号均跳过。首次初始化仍须独占，缺键或损坏按原规则拒绝。辅助区内使用直接 RocksDB 批写，无业务 native key lock。引擎在进入发布锁前取得身份，业务同步及读门规则沿用原路径。

用首段、跨段、既有批量窗口、并发、库隔离、上界和故障测试核对分配。进程终止试验分别在补段 WAL 同步前后停车，重开核对高水位与已确认业务。正式前后对照另计业务同步、辅助同步和物理 WAL 调用。
