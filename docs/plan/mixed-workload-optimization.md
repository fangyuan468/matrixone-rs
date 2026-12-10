# 混合写入归因与优化执行计划

基线版本：MatrixOne-RS `b6469bde`，普通同步 WAL、配对 WAL 关闭。目标是在可重复的混合读写下提高成功吞吐并控制长尾，保留提交、锁和恢复契约。当前候选只调整写者准入，放行取决于配对复测和分段诊断。

## 从哪里开始

[同机 P0 全量基线](../../compatibility/results/2026-12-08-mo-performance-baseline-linux-arm64.md)：Linux ARM64，2 vCPU / 4 GiB，10 张仅主键表各 100,000 行。`update_pk` 是 **按主键定位，更新非键列 `k`**。Rust 的混合更新三轮 5 / 1 / 4 TPS，MO 371 / 273 / 259 TPS。Rust 第二轮 713 次成功、15 次客户端约 100 秒读超时。分析侧的耗时中位数为 27.398 / 10.456 秒（Rust / MO）。优先处理每轮都复现的混合写差距。

**隔离边界。** Rust 的 `Engine::open_service` 调用 `open_configured(..., service=true)`；[`engine.rs`](../../crates/kernel/src/engine.rs) 将 `default_isolation` 固定为 `ReadCommitted`，显示值保留启动配置。`new_session` 各自复制；[`session_vars.rs`](../../crates/kernel/src/engine/session_vars.rs) 在服务模式只更新显示值。因此两端报告 RR 只证明配置表象；正式数据保留，用于评估当前产品。做跨引擎同语义对照前加两连接行为探针：A 开事务读取，B 更新提交，A 重读；同时测读己之写和回滚。另开两端均声明 RC 的批次，保存实际读值。若要实现真正 RR，先定公开语义、更新 ADR 并另行验收，不混入性能改动。

## 源码借鉴与移植边界

MO 固定在仓库 `upstream/matrixone.toml` 的版本；测速使用 4.2.9 镜像。固定源码用于解释可借鉴的设计，未建立该镜像与参考源码逐行对应。DuckDB 为单机参考，只比较机制。

| 具体问题 | 固定源码中的做法 | 在本项目采用什么、保留什么 |
|---|---|---|
| 哪些事务应该互相等待 | MO [`doAcquireLock` / `handleLockConflictLocked`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/lockservice/lock_table_local.go#L379-L550) 在锁表临界区按行或范围查冲突，把等待者、冲突键和持有者关联起来；DuckDB [`ChunkVectorInfo`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/table/chunk_info.cpp#L485-L515) 按实际行和版本判定更新冲突。 | 复用我们的事务逻辑锁，证明物理写范围可并发；行、唯一索引、目录、代次的保护分别列清。保留本地等待/取消语义；DuckDB 的乐观报错策略不能直接替代 MySQL 契约。 |
| 哪段提交必须有序 | MO TAE [`onApply`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/tae/txn/txnbase/txnmgr.go#L708-L739) 让 worker 等 `WaitWalAndTail` 再 apply。DuckDB [`CommitTransaction`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L455-L492) 区分事务管理锁与提交锁；[同步确认](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L577-L613) 以 WAL offset 为界，在可用路径上一次同步覆盖多个提交，异常有明确失效处理。 | 区分可并发准备、验证与有序发布、持久确认。继续使用 RocksDB 现有 commit owner；不引入分布式锁服务，不假设 RocksDB 有 DuckDB 的发布/持久水位。只有同步已被测为主导才单独立项组提交。 |
| 热门二级索引候选溢出 | DuckDB [`table_scan.cpp`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/function/table/table_scan.cpp#L1165-L1215) 用行数比例与绝对阈值限制 ART 收集的 row ID，支持回到表扫描。MO [`pushdownFilters`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/pushdown.go#L29) 提供谓词下推入口，[`estimateFilterBlockSelectivity`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/stats.go#L1041-L1061) 区分可用 zonemap 的表达式。 | 同一快照内有界选路、保留剩余谓词；估计用于选择，实际命中与块读取用于验收。现有 `SELECT` 和 `UPDATE` 会报 1037，JOIN 却可返回，适合作为跨算子反例。P0 的主键负载不计这一项收益。 |
| 聚合外排的粒度 | DuckDB [`MaybeRepartition` 和状态压力判断](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/radix_partitioned_hashtable.cpp#L628-L716) 将内存压力与分区增长联系起来。 | 先测 Q18 各算子建表、外排写读和归并；按总内存预算选择分区。验证无外排 Q9/Q13、空值、重复键和倾斜数据。Q6 的跳块和解码属于扫描单独验收。 |

## 归因：共享点写被排他提交队列长期挡住

下表是诊断镜像中每条 UPDATE 的平均墙钟时间，单位 ms。外层门等待从 `write_wait` 的条件变量等待处直接计时，逻辑锁等待单独计量。表中省略候选绑定、打开原生写事务等阶段，完整分解见实验目录。

| 负载 | UPDATE 样本数 | 总耗时 | 逻辑锁等待 | 外层写者门等待 | 读改写执行 | 提交 |
|---|---:|---:|---:|---:|---:|---:|
| 单线程更新 | 5610 | 4.1 | 0.001 | 0 | 0.7 | 2.0 |
| 20 线程更新互异键 | 9834 | 50.0 | 0.002 | 0 | 1.5 | 29.3 |
| 20 线程更新同一键 | 5237 | 95.0 | 88.7 | 0 | 1.7 | 2.1 |
| 互异键更新 + 20 点查 | 3679 | 123.6 | 0.036 | 0 | 5.2 | 62.7 |
| 互异键更新 + 20 删除插入事务 | 40 | 13044.0 | 0.003 | 12469.5 | 6.7 | 495.6 |
| 互异键混合 20+20+20 | 361 | 1369.4 | 0.008 | 1304.2 | 6.3 | 35.3 |
| 随机键混合 20+20+20 | 216 | 2300.3 | 42.5 | 2165.8 | 4.6 | 57.0 |
| 撤掉干扰，再跑 20 线程互异键 | 6040 | 81.8 | 0.005 | 0 | 2.0 | 47.2 |
| 官方客户端十分钟混合重放 | 140 | 85437.4 | 0.008 | 83987.4 | 169.0 | 30.6 |

**调用链。** `engine/row_lock_sql.rs::candidate` 对此表的主键点写产生共享写资格。自动提交 UPDATE 在 `Engine::write_wait` 请求共享许可；`Session::finish_transaction` 对非空 staged 写集申请排他许可，持有期间重放并调用 `commit_sql_write`。只要有排他者排队，`waiting_exclusive == 0` 不成立，新共享写便不能进入。持续到达的显式事务能让更早等待的共享写长期得不到机会。`rocks.rs::begin_sql_write` 还有底层 lease；上表门等待不包含打开 lease 或提交同步。

**反证。** 同键更新的时间主要花在逻辑锁上；分散键、仅加读、撤掉事务写干扰时，外层门等待均为零。即使两类写完全分开键空间，加入显式删除插入事务后，外层门等待仍占更新耗时约 96%。这足以把首项优化限定到写者准入。排他持有者内部的重放、发布和同步各占多少，仍需单独测。

**独立重放。** 新库核对十表摘要，再按官方客户端先运行 10 分钟点查、后运行 10 分钟混合。140 条 UPDATE 服务端记录，对应客户端 40 次成功、100 次错误；累计服务端时间的 98.3% 落在门等待。按最慢 5% 附近的尾部样本累计时间算，该比例为 99.3%。诊断重放比 P0 三轮更慢；绝对吞吐继续引用无插桩的 P0。样本按数量核对，不能逐笔判定客户端报错后的服务端提交结果。

**复现材料。** P0 证据下的 `write-attribution.P0vURl/` 保存 `instrument.py`、`build.sh`、`diag.sh`、`controls.go`、`analyze.py`、原始 `.phases`、`.tsv`、客户端报告和 `phases-final.txt`。诊断基于冻结源码和原构建层，仅增加 UPDATE 分段计时。八组 Go 对照在同一实例按表中顺序发请求 25 秒后排空；互异键由不同线程和组占用不相交的余数类。相邻日志窗口有秒级交叠，用客户端计数和完全相同的前后缀核验去重。官方重放另用空库，两次十表初始摘要均与 P0 一致，无 OOM。

## 分阶段交付

1. **先固化进度反例。** 在 `engine.rs` 的写者准入 owner 下用确定性同步安排：先持有一个排他许可，再让一批共享点写、后到的排他提交和更晚的共享点写依次排队。验证跨批次许可次序；另用短测拆分排他持有者的重放与同步写调用。旧实现在受控顺序下应能复现后到排他者越过早到共享者。覆盖同键确实冲突、取消、超时与队列排空，避免纯计时断言。
2. **先修公平性，保留发布规则。** 在现有写者门按到达顺序授予许可：队首连续共享请求可成批进入；已等待的排他请求形成批次边界；后来的排他者不能越过早到的共享批。处理取消移除、permit 释放、引擎停止和未知提交唤醒。保留 staged 提交排他、逻辑锁、底层 lease 和同步 WAL。确定性验证两类写均有进展，检查 DDL、维护和配对 WAL 开关。该改动不要求数据迁移。
3. **按证据缩小排他区。** 第 2 步后若排他持有或队列等待仍主导，才移动与当前目录和代次无关的私有准备。放宽发布许可之前，列出每个物理写键、行身份、唯一索引、目录和共享元数据的保护；无法证明安全的形状保留排他。验证同键、唯一键、DDL 换代、封块与重放竞态、回滚、保存点、预算、提交前后强杀恢复。改变事务/持久化规则先写 ADR；若涉及持久业务表或存量迁移，另行审批。
4. **条件性开展其他工作。** 只有同步确认成为主导才单独评估有界组提交。分析线分别验有界索引候选回退、块读取与聚合外排；每次交付一个机制。索引回归验 SELECT/JOIN/DML、剩余谓词和锁后重验；分析回归验原版 22 条及未参与调参的同类查询。不要以分析侧收益替代混合写验收。

### 删除插入降速：如何区分准入与提交成本

公平队列重新分配同一扇门的许可：旧版可连续授予排他事务，候选允许排队较早的共享点写批次先进入。若 UPDATE 加速而删除插入降速，先核对删除插入的排他等待是否上升、拿到许可后的持有时间是否变化；两项可以同时发生。用冻结旧版和候选各跑一遍相同的混合负载，分别记录暂存 `COMMIT` 的外层门等待、原生写事务打开后的许可持有时间、重放、发布和原生提交。`replay_into` 的行 ID 预留和 `commit_sql_write` 的事务 ID 预留都会经 [`column_reserve_ids` → `column_sync`](../../crates/kernel/src/rocks/column_space.rs) 单独发出同步写；从重放和发布中单列这两段。ID 预留和原生提交计时均包含写入与同步，可用来判断同步写路径的整体成本；确认 `fsync` 占比需要单独计时。结合客户端成功与错误数校对样本；释放许可后记录日志，避免把诊断输出算进排他持有时间。

- **MO：按冲突保护，按阶段确认。** [`handleLockConflictLocked`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/lockservice/lock_table_local.go#L509-L542) 把等待者挂到实际冲突键；[`preWal`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/tae/txn/txnbase/txnmgr.go#L643-L664) 先查冲突、挂接多版本状态，再分配准备时间戳；[`WaitWalAndTail`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/tae/txn/txnimpl/store.go#L777-L794) 等日志及事务变更流收集后才进入应用阶段。借鉴粒度和阶段划分：本项目继续用逻辑行锁保护实际冲突；放宽排他许可前证明目录、行身份、索引和写入代次各有保护。MO 参考源码里的并发边界由其多版本存储和日志共同支撑。
- **DuckDB：私有准备前移，发布顺序与持久确认分开。** [`CommitTransaction`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L419-L480) 在进入提交锁前预刷事务私有批量追加块；进入提交阶段时允许其他事务继续运行，并保留独立的提交锁来排序。其 [`SyncUpTo`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/write_ahead_log.cpp#L577-L625) 以日志偏移合并持久确认；成功才推进水位，失败则阻断后续同步。对应到 `StagedWriteTxn::replay_into`，写集快照提取、字节量估算和内存预留属于可先测量的私有准备；表身份及主索引、当前行版本、实际原生写入和发布继续在受保护边界内校验。只有实测确认纯同步等待主导，并证明 RocksDB 的发布、快照和恢复边界后，才评估组提交。

- **持久 ID 分配另有成熟先例。** MO [`AllocateIDByKeyWithBatch`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/logservice/hakeeper_client.go#L438-L487) 先向 [HAKeeper](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/logservice/store.go#L822-L832) 申请号段，再从内存消费，耗尽时才重新申请。DuckDB [`InitializeAppend` / `FinalizeAppend`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/storage/table/row_group_collection.cpp#L714-L839) 从表的行组集合取得追加起点，按追加行数推进内部行号。若 ID 预留实测占比高，优先验证 MO 式号段能否复用 Rust 现有的持久高水位：落盘成功后发号、重启丢弃未用段、未知结果继续隔离、提交顺序仍由列式发布水位决定。DuckDB 的行号依附表追加布局，本项目的行 ID 和事务 ID 另有版本、索引和恢复使用方。

### 短测结论与下一项试验

25 秒的互异键混合写中，公平候选的删除插入成功吞吐由 186.88 降至 118.68 笔/s，UPDATE 由 1.60 升至 122.08 笔/s。删除插入平均等门时间升约 61 ms，开原生事务后平均持有时间反而缩短约 0.49 ms；删除插入单项吞吐保持在同一量级。这组短测把眼前的吞吐交换定位到准入竞争。它不解释每次十分钟波动。

锁内最值得缩短的是 ID 预留：在公平候选的混合写中，行 ID 与事务 ID 预留合计占持有时间 70.3%；可前移的写集准备平均约 0.001 ms。先在新建合成库中验证 MO 式预留号段。比较项为同一个公平候选，变项只包括小额内部 ID 预留；最终业务提交保持同步。若实测有收益，产品候选需验证并发递增、批量预留、耗尽和上界、拒绝及未知同步、故障后重开不重用、发布顺序、配对 WAL、恢复和旧库可读性。保留 DuckDB 的私有准备与同步拆分作为其他阶段的候选路径。

隔离号段原型两次均缩短混写的排他持有（4.749 → 2.213 ms、2.982 → 1.981 ms），合成库可在进程强杀后重开，原公平候选也能接续读写。随机键加点查的满载短测中，原型相对旧版的两个写入中位数改善，点查下降 56.4%，触发保护线。近似等写入量对照中，原型点查两轮均更快。同一诊断镜像的点查采样显示，读快照门平均等待 0.643 → 1.190 ms，其余内核执行 0.967 → 1.820 ms；读门约占内核点查时间 37–38%。读回退跨多个阶段，取消读门缺乏证据，同时会影响未知提交隔离。下一步用点查诊断拆开剩余执行（块读取与解码、目录及索引查找），量化各项在高写入速率下的增量，再决定是否验证读侧优化。可见性参考 DuckDB [`StartTransaction`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L83-L109) 与 [`GetDurableSnapshot`](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L362-L385) 的已持久化快照边界，以及 MatrixOne [`UpdateSnapshot`](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L720-L746) 通过时间戳等待器推进快照。产品保持确认后可见、未知结果隔离和同步持久性。

### 放行与回退

- **先做短对照。** 每次只验证一个机制。用小型合成夹具跑几十秒，分开比较删除插入单项、互异键混合写及必要的同键反例；用相同构建、配置和测试条件对照修前修后。先看成功吞吐、请求错误、门等待和各提交阶段，噪声会改变判断时再重复短测。短对照触发回归时回到分段归因，暂缓完整集成。
- **候选集成就绪后集中验收。** 两类写入在短测中达到门槛，事务可见性、取消、强杀恢复和 `make check` 通过后，用相同数据、资源、持久性和原版客户端做一批三轮交替配对，保留 MO 基线。逐轮报告成功、错误、吞吐和延迟，错误和超时计入分母。三轮候选 UPDATE 均零超时、吞吐每轮优于对应基线，短测同口径门等待 p95 至少减半；删除插入和点查的中位吞吐降幅不超过 10%。集成门槛未达到时，保留结果、暂停放行并回到短测。
- 分开交付测试、调度、可选提交优化。第 2 步可回退到旧授予策略，无持久格式变化。出现任一方持续饥饿、错误成功确认、原子性或恢复破坏，立即停止后续阶段。逐轮数据保留到 README；调整超时、降并发或放宽持久性不计作达标。
