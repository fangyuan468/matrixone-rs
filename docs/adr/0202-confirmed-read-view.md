# ADR 0202 同步提交中的已确认读视图

日期为 2026-12-19。基线为 `e14d7f1b24baac10a520c9babf1c76a7cf4c0e3f`。决定暂缓，维持现行同步读门。

## 同类实现

固定 MatrixOne 的 `UpdateSnapshot` 从 push 模型的 `timestampWaiter` 取 RC 读点。`GetTimestamp` 在已应用时间达到请求下界时返回最新已应用点的下一时间戳，否则按请求上下文等待。mors 单机由同步提交返回与本地 RocksDB 快照建立这个下界。 [UpdateSnapshot](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L720-L746) · [GetTimestamp](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/timestamp_waiter.go#L62-L80)

DuckDB 的 `StartTransaction` 同时限制事务版本和目录版本，`GetDurableSnapshot` 从最早未同步事务确定两者上界。通过 `SyncUpTo` 后才确认该提交，一次同步可覆盖多个提交，失败使库失效。它能用 undo 版本和目录版本表达边界。mors 本实验保留每笔同步，目录、索引、数据都依赖 RocksDB 物理快照，目录或权限提交可以保持相同列存水位。 [读视图](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L83-L110) · [持久边界](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L362-L382) · [同步与失败](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L574-L616)

## 候选与回退条件

保持单笔同步和提交锁。生产同步路径在进入 native commit 前，持列存保护锁固定上一份物理快照。普通会话读经过同一把保护锁选择该快照并登记各自的水位。同步成功后，在返回客户端前移除共享入口，后续取最新物理快照。提交锁串行化 DML、普通目录、权限和维护发布。始终由同一物理快照提供目录、索引和数据。私有暂存、高水位辅助写沿用自身同步规则。最新读取、锁定读和写事务刷新沿用既有入口。

临时共享快照只覆盖同步窗口，不在空闲时驻留。提交者的 writer lease 排斥并发 GC。语句取得共享快照后沿用现行水位登记及释放，保护其引用的 MOBJ。共享入口只持有裸物理视图的共享所有权，读者用现行 `Arc<Inner>` 保持 RocksDB 实例存活。快照必须在 RocksDB 关闭前释放。

原生调用前拒绝或回滚沿用原行为。原生结果未知时先封锁后续读写，再撤掉旧视图。重开以磁盘为准。已有读者继续持有已确认快照。维护仍用原来的 GC 保护和独占写租约。格式保持 91。

现行读门省去每笔提交额外取得和释放原生快照的成本，目录和数据由同一次最新物理快照获取。候选只有在确定性验证与交错配对均通过，且读尾改善超越同版波动、写和纯读及回收无可归因退化时方可保留。否则从交付移除候选，保留测量作为 B-07 的输入。

## 实验决定

双会话验证证实，固定已确认物理快照可以让普通 RC SELECT 先于另一笔同步 COMMIT 返回，并在提交成功后及时切换视图。目录同水位变更、未知封锁、冷对象读取和回收也通过定向验证。普通构建的混跑读 p99 三对方向不一致，混跑写和纯读的 p99 均出现连续三对上移。固定写速率后，两对读尾改善仍未重复，写尾继续上移。证据未达到生产保留条件。B-07 从现行同步读门验证 RC 和 REPEATABLE READ 的实际读点。共享写事务刷新与发布入口的提交锁竞争保留独立的证据。 [逐轮报告](../benchmarks/b06-confirmed-read-view.md)
