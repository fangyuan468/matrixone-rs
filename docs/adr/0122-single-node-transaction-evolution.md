# ADR 0122：单机事务存储边界与分布式演进禁区

日期：2026-11-14。状态：有界审查与取舍记录；接续 ADR 0002、0003、0004、0007、0014、0060、0095，本次仍不改变现有实现。

> 2026-11-16 实现续记：只读事务已改为稳定快照并在首次持久写时升级，见 [ADR 0124](0124-read-snapshot-first-write-upgrade.md)；显式 RC 语句快照、真实隔离变量和 RC 单写者等待见 [ADR 0125](0125-read-committed-snapshot-and-writer-wait.md)。下文 `Option<WriteTransaction>`、BEGIN 即持有写许可、固定 `SERIALIZABLE`、所有竞争立即 1205 及没有等待队列等描述是本次审查时的事实；分布式演进、细粒度锁、恢复和持久性约束继续有效。

## 范围与结论

初轮审查基线为 `6ea14408b62e1f772ceeb29966d2a9406b3e0b5d`；本轮补充取舍时在 `583c37fd42204f5ecf26499ea622300acd3c851c` 复核当前代码并运行指定窄测。MO 源码固定为 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。本记录区分已有实现、已有设计约束和未来未定，不把目标架构、MO 或候选项目的能力写成本仓库已有能力。最终范围仍包括 MO 的事务、存储、分布式、恢复和运维对外能力；先单机、后分布式只是实施顺序。

**结论：Confirmed，现有 redb 底座可以继续承担当前单机阶段；没有发现需要现在替换存储、增加分布式框架或修改代码的真实演进阻断。** 单写者、本地快照、进程内许可和序号自主提交都有清楚边界。真正禁止的是把这些本机机制当作跨节点事务、quorum、锁或 fencing 保证。未来启用自动重试、分片或复制前，必须按本记录先补齐对应协议和故障验收。

## 逐项审查：已有实现与参照

### 1. 事务身份、会话边界与 DDL 提交事实

**已有实现。** `Session` 持有不可变租户、当前数据库、`Option<WriteTransaction>`、写许可和 `autocommit`；`BEGIN` 先提交旧事务再开始，`SET autocommit` 先提交已有事务，`COMMIT/ROLLBACK` 统一结束（`crates/kernel/src/engine.rs:62-83,480-505,1078-1086,1114-1158`）。`autocommit=0` 时，实际语句按需开启隐式事务。已支持的库表、视图、索引 DDL 与行写入复用该事务（`engine.rs:832-867`、ADR 0095），不存在 Go 侧第二套 DDL 提交。

当前 ABI 返回 `in_transaction` 和 `autocommit`，没有持久事务 ID、请求幂等键或跨重启事务状态查询（`crates/kernel/src/types.rs:258-264`）。连接/句柄只标识本进程会话，不能充当恢复身份。

**参照与判定。** [MO `TxnHandler`][mo-txn-session] 管理 operator 生命周期，[operator 显式携带事务 ID 和 SnapshotTS][mo-snapshot]。**Partially confirmed：** 本仓库已有单机会话与提交边界；完整 MO 事务语句分类、持久事务身份和恢复 API 尚未实现。

### 2. 快照、隔离、读己之写、可见性与冲突

**已有实现。** 活跃事务使用 `View::Write` 读取自己的未提交目录和行；非事务读在每次访问时新建 `begin_read` 快照。redb 读事务只看到创建前已提交内容；提交完成后新快照可见，旧快照保持稳定（`engine.rs:1026-1074`、`crates/kernel/src/storage.rs:90-94`）。目录、行、索引和格式版本在同一写事务提交（`engine.rs:974-975`、`crates/kernel/src/indexes.rs:263-359`）。

写冲突由唯一写许可提前排除，另有主键和同步二级唯一索引检查。`transaction_isolation`/`tx_isolation` 固定报告 `SERIALIZABLE` 只描述当前单机模式（`crates/kernel/src/variables.rs:209-214`），不构成多写者、完整 MO RC/隔离级别或分布式隔离证明。

**参照与判定。** [redb `begin_read`][redb-read] 是本地快照依据；[MO RC 提交路径等待提交时间戳对应的 logtail 应用][mo-apply]，体现提交与可读水位的区别。**Confirmed：** 当前已有本地读己之写和提交后新快照可见性。**Unverified：** 完整 MO 隔离级别和并发历史兼容性。

### 3. 只能留在单机内部的写许可与进程内同步

**已有实现。** `Engine.writing.compare_exchange` 获取主库唯一写许可，竞争立即返回 1205，不排队（`engine.rs:277-295`）。redb 默认 `SingleWriter` 的文件锁限制本机数据目录 owner；它不等于分布式 leader。`Permit::drop`、`Session`/`Registry` 的 `Mutex`、`RwLock`、`AtomicBool`、`cache_epoch` 和 `stopped` 都是进程内机制（`engine.rs:43-60`、`crates/bridge/src/database.rs:298-340`）。

**参照与判定。** [redb 并发文档][redb-concurrency] 明确单写事务与进程模式，[MO 锁表][mo-lock] 另有按事务等待与释放路径。**Confirmed：** 这些机制只保证当前单机准入和资源生命周期，未来必须替换或置于每个分片 owner 内；不得作为分布式并发、隔离或存活证明。

### 4. 行、表、范围锁及跨语句生命周期

**已有实现。** 当前**没有**行锁、表锁、范围锁、锁等待队列或 SQL `GET_LOCK` 锁协议。`engine/user_locks.rs` 的 `user_locks_v1` 只是账号禁用元数据（该文件 `:1-5,30-43`）。唯一的跨语句排他资源是 `Session.permit`：显式/隐式事务持有到提交、回滚、关闭或 fatal 清理；自动提交写语句由局部 `_permit` 持有到语句结束（`engine.rs:869,974-1004,1114-1158`）。序号 `Mutex` 仅在单次自主分配/创建调用内持有（`crates/kernel/src/sequences.rs:78-127,190-293`）。

**参照与判定。** [MO local lock table][mo-lock] 按事务 ID 管理锁与等待，[operator 在事务结束时 unlock][mo-apply]。**Confirmed：** 本仓库只有事务级单写许可，没有可描述为行/表/范围锁的所有权协议。多写者实现前必须另行定义锁 owner、语句/事务生命周期、隔离交互和恢复。

### 5. 死锁、超时、取消与清理

**已有实现。** 单写许可失败即返回，不形成 SQL 行锁等待环，也没有死锁检测器。当前没有独立事务超时；gateway 为每次查询创建 5 秒 context（`internal/gateway/server.go:268-273`）。Go 在 context 结束时设置 native cancel，但仍等待同步调用返回（`internal/kernel/database.go:360-400`）。Close 先取消、等待进行中的调用，再关闭 Session；bridge 随后丢弃未结束事务和许可（`database.go:322-337`、`crates/bridge/src/database.rs:298-309`）。

Rust 在验证和准备阶段检查取消；有界行应用开始后完成该语句及索引应用，晚到取消不会把已应用或已提交写入解释成回滚（`crates/kernel/src/write.rs:1545-1560`）。显式事务中的非 fatal 语句错误本身不结束事务；fatal 错误丢弃事务、许可并停用引擎（`engine.rs:350-375`）。

**参照与判定。** [MO waiter][mo-waiter] 处理通知与超时竞态，[deadlock detector][mo-deadlock] 遍历等待关系并中止选中的事务。**Partially confirmed：** 本仓库已有本机取消和资源清理，且超时/断连不能证明未提交；尚不具备 MO 锁等待、死锁处理和完整事务超时语义。

### 6. 重试幂等与 unknown 提交结果

**已有实现。** 没有自动事务重试或请求去重。1205 文案包含 retry，但不是 replay 协议；尤其 `BEGIN` 会先提交旧事务，不能对原事务整体盲目重放。普通准备阶段失败和未开始写入的许可竞争有确定的局部结果，主库 `commit` 错误则包装为 `commit outcome unknown`，走 fatal 停用路径（`engine.rs:243-245,350-375,974-975,1129-1130`；`crates/kernel/src/types.rs:11-16,37-41`）。

`Error.fatal` 不经过 ABI 序列化，外部目前只能得到通用 1105 和消息文本，没有稳定的 unknown 机器分类或事务状态查询。调用方遇到 commit 错误、提交后的进程/响应失联，必须停止自动写入重试、关闭并按恢复流程重开，再用已知业务事实对账；相同写入是否执行过不能靠猜测。序号提交错误只说明序号分配结果 unknown，不能据此推断主事务提交结果。

**参照与判定。** [MO 区分 NeedRetry/CannotRetry/TxnUnknown][mo-unknown]，unknown 是独立类别；[MO 恢复路径][mo-recovery] 根据持久状态继续解析。**Partially confirmed：** 当前 fatal/unknown 方向正确，但尚无可编程恢复身份和幂等协议。未来自动重试必须先有稳定事务/请求身份、durable decision 查询及重复应用去重，不能依赖连接号、字符串匹配或“超时就回滚”。

### 7. 未来跨分片原子提交与未决恢复

**已有实现。** 没有分片、prepare、协调者、参与者恢复或跨分片事务代码。[ADR 0002](0002-local-and-cluster-topology.md) 已规定参与者 prepare、协调者 durable decision、恢复解析，以及“参与者复制提交不等于全事务提交”。

**参照与判定。** [MO 单分片走 1PC，多分片 prepare 后异步完成参与者提交][mo-commit]，[恢复时依据 Prepared/Committing 日志决定继续提交或回滚][mo-recovery]。**Confirmed（设计约束）/Refuted（已有实现）：** 未来任一准备记录和决策都必须绑定事务 ID、参与者、分片 owner/epoch、写集和提交时间戳；决策及重复 prepare/commit/abort 必须幂等。旧参与者不能自行猜测全局结果，恢复必须能查询权威决策。协议选型和记录承载位置仍未定，本轮不创建空协调器接口。

### 8. 日志持久性、状态机应用与可见性

**已有实现。** 主库使用 redb `Durability::Immediate` 的 COW 本地提交；成功返回后，新 `begin_read` 能看到原子发布的目录、行和索引。这里没有独立复制日志或单独状态机应用阶段。`mo_ctl SYNCCOMMIT` 只是创建新 redb 快照的屏障（`crates/kernel/src/engine/sync_commit.rs:80-100`、ADR 0060）。

**参照与判定。** [redb Immediate commit][redb-commit] 承诺其本地持久条件，不承诺 quorum；[MO RC 等应用水位][mo-apply] 和 [Raft 论文第 5 章][raft] 都区分日志持久/已提交与状态机应用。**Confirmed：** 本地 fsync/COW 成功不能冒充复制持久或 quorum 提交。未来必须分别记录日志位点、全局提交决策、状态机应用位点和可见性发布时间；读不到所需应用水位时只能等待、转发到合格 owner 或明确失败。

### 9. 租约、epoch 与 fencing

**已有实现。** 单机只有一个主库写 owner，没有租约、leader epoch、placement 或旧 owner fencing。`cache_epoch` 是缓存失效计数，`stopped` 是本机错误闩锁，redb 文件锁是本机目录保护，三者都不是可跨故障切换验证的 fencing token。

**参照与判定。** [MO HAKeeper 状态机拒绝旧 term 命令][mo-term]，[LogService checker 比较 shard epoch 并识别 zombie][mo-epoch]；这些是协调元数据参照，不证明任意数据写路径已自动 fenced。**Confirmed（设计约束）/未来未定：** 迁移或多 owner 前，权威写入端必须对每个变更校验分片、对象和单调 epoch，包括序号分配、DDL、索引回填和恢复重放；只在 gateway 验 lease 不足。具体租约、元数据共识和 token 格式尚未选择。

### 10. DDL 与目录一致性

**已有实现。** 持久目录位于主库 `CATALOG/DATABASES`，行位于 `ROWS`，同步索引位于 `secondary_indexes_v1`；它们由调用者同一个 `WriteTransaction` 修改和提交（`crates/kernel/src/storage.rs:5-9`、`crates/kernel/src/indexes.rs:348-359`、`engine.rs:832-867`）。租户键由可信数字 ID 加前缀，不能由客户端名称伪造（`storage.rs:79-93`、ADR 0014）。权限缓存和临时对象代际是派生/会话状态，不是第二份持久目录。临时表使用会话私有存储，不能据此推断全局持久可见性。

**参照与判定。** [MO `TxnHandler` 将同一 operator 交给 storage.New][mo-txn-session]，而不是由连接层另建目录事务。**Confirmed：** 当前持久目录、数据和索引具有同一提交权威。未来 catalog 中的稳定对象身份到分片 placement 的映射也必须属于该权威；Go 管理面、查询缓存和副本派生目录不得独立提交可分歧真相。

### 11. `mors.redb` 与 `sequences.redb` 的自主边界

**已有实现。** `Engine` 打开同目录下固定的 `mors.redb`，`Sequences` 按需打开 `sequences.redb`，使用独立 `Mutex<Database>` 和 Immediate 自主提交（`engine.rs:90-96`、`crates/kernel/src/sequences.rs:33-55,78-127`）。序号在业务行前提交；主事务失败、回滚、断连或崩溃后允许空洞，对象 ID 不重用，同一对象代际内已分配值不因此重用（`sequences.rs:128-183,190-293`）。回滚建表可留下不可达对象。

主库 FORMAT 保存 sidecar 随机身份，schema 保存全局分配的 sequence object，计数器键为 `object/slot`；`next_object` 全库递增。对象 ID 不重用，同一序号对象内已分配值不因业务失败、回滚或崩溃重用；`TRUNCATE` 创建新序号对象并从 1 开始（`crates/kernel/src/write.rs:1280-1300`）。身份校验能发现拿错文件，不能发现同身份旧快照回退；当前备份必须保留同一恢复点的两个文件，在线备份尚未支持（ADR 0004）。

**参照与判定。** [MO incrservice SQL store][mo-sequence] 通过 `ExecTxn` 执行区间分配、等待 committed logtail 应用并处理分配重试；其计数器范围分配路径不能直接当作主业务事务中的普通行更新。**Confirmed：** 自主提交是明确语义，序号提交与主事务提交不是同一原子事实。分片/复制时必须让序号高水位和对象身份随数据 owner 一起复制、迁移和 fence，或使用具有同等不重用保证的分配协议；不得让各分片从相同初值独立发号。主事务 unknown 时序号可能已前进，序号 unknown 时也不能推断主事务结果。

## 已有设计约束：现在必须避免的硬编码与最小边界

以下约束现在生效，但不要求新增框架：

1. **提交事实归 Rust 数据 owner。** SQL 目录、行和同步索引继续使用同一事务提交。C ABI/Go 只传递请求和结果，不自判提交，不维护另一份目录。新副作用必须明确归入同一提交，或像序号一样声明自主语义、owner 和恢复边界。
2. **视图边界保持明确。** `View::Write` 表示读己之写，`View::Read` 表示指定快照。未来远程视图必须同时携带租户、目录版本、分片/owner epoch 和读水位；不能把 redb 句柄泄漏成公共协议，也不能以缓存新代替提交可见。
3. **结果分为确定未提交、确定已提交、unknown。** 已进入提交临界区后的错误、断连和响应丢失均按 unknown 处理，除非权威决策另有证明。重开和恢复先核对事实；任何自动 replay 先解决稳定身份、持久决策与幂等去重。
4. **会话身份与恢复身份分离。** 当前连接句柄可以继续只管理本机会话。实现重试、迁移或跨分片时再引入稳定事务/请求 ID，并让它贯穿目录写集、prepare、提交决策、序号副作用和日志；不得硬编码“连接号即事务号”。
5. **数据归属来自同一目录权威。** 当前数字租户前缀保留；未来为持久对象分配稳定身份和 placement，不把文件名、显示名、连接所在节点或进程号当永久分片身份。分片后的目录与数据仍共享同一事务决策链。
6. **owner 校验位于实际写入权威。** 准入层可以拒绝明显过期请求，数据 owner 仍须验证 epoch，覆盖主库和自主序号。内存 `cache_epoch`、文件锁和进程存活都不能替代 fencing token。
7. **提交、应用、可见性分别可追踪。** 单机 redb 可以将本地持久提交和原子发布合并为一个步骤；复制实现必须能证明 ACK 所覆盖的持久条件，并用应用水位约束读取。不得将“有 Raft 日志”直接等价为“事务已对客户端可见”。
8. **序号保留空洞和对象代际边界。** 分片或缓存优化只能改变分配效率，不能意外重置高水位、复用旧对象 ID、让同身份旧副本继续发号，或伪造主事务与序号的原子回滚。`TRUNCATE` 等显式重置必须保持当前新对象代际语义，不能与故障回退混淆。
9. **统一事务保留完整目标。** 后续同一 MO 体系内的跨库、跨显式授权租户事务必须共享一致快照并整体提交或回滚；授权执行上下文与数据租户身份分离，多连接独立提交或补偿不满足目标。当前不可变单租户会话和单写许可继续只代表单机边界，不得硬编码为未来身份或提交协议；跨实例 Data Branch 不等同跨独立实例分布式事务。
10. **整体分支覆盖两个持久文件及安全闭包。** 当前无 Data Branch、snapshot 或 PITR，redb COW 不宣称低成本租户/实例分支。单机稳定后实现租户级、实例级尤其跨实例可写分支时，`mors.redb` 与 `sequences.redb` 必须共享一致点，并同时处理源版本保留/GC、元数据/数据/序号/依赖闭包、权限凭据和外部任务安全、格式与加密边界及恢复验证；源写隔离、源回收不损分支。固定 MO 已有表/库/账号/集群 snapshot/clone、跨账号 `TO ACCOUNT` 和 branch protect snapshot，可作为后续对齐基础；当前不改存储底座、不预选技术栈，也不对生产数据执行分支操作。

## 允许保留的单机内部实现

| 机制 | 当前允许的含义 | 分布式启用前的替换/包裹边界 |
|---|---|---|
| `Engine.writing` + `Permit` | 单主库写准入、立即 1205、会话生命周期 | 分片 owner 的冲突/锁协议；不能作为跨节点互斥 |
| redb `SingleWriter` + Immediate COW | 本地目录独占、单文件原子持久提交和恢复 | 分片本地存储可继续复用；提交 ACK 另由复制/持久协议证明 |
| `View::{Read,Write}` | 本地快照和读己之写 | 远程快照、目录版本、owner epoch 和应用水位 |
| `Mutex`/`RwLock`/Registry/取消 `AtomicBool` | 本机句柄、会话和临界区生命周期 | 节点内继续可用；不能承担分布式锁、owner 或取消证明 |
| `cache_epoch`/临时对象代际/`stopped` | 缓存失效、会话对象隔离、本机 fatal 闩锁 | 不能持久化为 leader epoch 或全局事务状态 |
| `sequences.redb` + 序号 `Mutex` | 单机自主提交、允许空洞、同一对象代际不因失败/回滚复用 | 随分片复制高水位并 fence，或换成等价持久分配协议 |
| 单机 `SYNCCOMMIT` 快照屏障 | 证明新本地快照包含此前已提交内容 | 多节点读水位/混合时间戳协议另行设计 |

## 按决策记录取舍、候选与采用门禁

本节补齐“为何这样选、对标谁、何时放弃候选”。`保留`指当前实现继续有效，`不沿用`只限定当前阶段或指定场景，`待验证`表示尚无足够证据定案。除 redb 外，下列外部项目均未接入正常产品构建；SQLite 仅是默认关闭的 experiment feature。机制参考不代表已有对应能力，也不授权省略引入时的版本与许可证审计。

### 候选证据、许可证与维护成本

以下来源于 2026-11-14 读取的官方设计资料、锁定 crate 或官方仓库许可证。候选数量按问题场景收敛，不用项目知名度代替适配证据。

| 场景与候选 | 官方机制证据及许可证 | 采用边界与实际维护成本 |
|---|---|---|
| 当前单机嵌入式 redb 4.5.0 | [COW B+tree][redb-cow]；Immediate 默认路径更新备用 commit slot、切换主 slot 并 fsync，重开选取有效校验和槽位（[锁定源码 `transactions.rs:1494-1553`][redb-commit-source]）；`MIT OR Apache-2.0`（锁定 `Cargo.toml:40-45`，[上游源][redb-license]） | 已是精确锁定依赖，无新增集成。仍需自行承担 SQL/MVCC/目录语义、两文件序号一致性、损坏与文件系统故障矩阵；本地持久能力没有跨机副本含义。 |
| 单机嵌入式 SQLite WAL | [WAL 官方设计][sqlite-wal]：提交记录追加到 WAL，读者固定 end-mark，单个 WAL 同时只有一个 writer；checkpoint 受长读者约束，`-wal/-shm` 及同机共享内存是运维边界。[公有领域声明][sqlite-license] | 只可作为本地 COW 的替代实验，不提供分布式提交。Rust 引入还需绑定、VFS、`synchronous`、checkpoint/GC、备份和 native 故障测试；迁移现有格式没有已证明收益，因此当前保留 redb。现有 `rusqlite` experiment 的绑定与 bundled 许可已登记在 `NOTICE`。 |
| 隔离与非事务序号 PostgreSQL 18 | [隔离文档][pg-isolation]区分语句快照 RC、Snapshot Isolation 的 Repeatable Read 与带序列化失败处理的 SSI Serializable；[序号文档][pg-sequence]规定 `nextval` 原子分配、回滚不复用及空洞。[PostgreSQL License][pg-license] | 只采用可检验的语义参照，不引入服务器。真实复用需独立进程、SQL 方言/目录适配、运维与升级；本场景没有这样做的需求。许可证允许参考和复用，但复制代码仍需保留版权与条件。 |
| 分布式事务 TiKV / Percolator | [官方协议][tikv-percolator]以 `start_ts/commit_ts`、primary/secondary lock 和 write record 判定提交点；遇锁查询 primary 后 roll-forward、rollback 或等待。[Multi-Raft][tikv-multiraft]按 Region 分组合并存取日志及应用。[Apache-2.0][tikv-license] | 仅用于未来分片事务/锁状态设计。实际引入还需 RocksDB、复制组、时间戳、RPC、调度及故障运维；不能把一个 KV 客户端当 MO SQL/事务层。其 primary 记录与独立协调者 decision 只能择一经证明的全局提交权威。 |
| 向量化执行 DuckDB | [Vector/DataChunk 官方设计][duckdb-vector]采用固定大小列向量，默认 2048 行，并有 flat/constant/dictionary/sequence 表示。[MIT][duckdb-license] | 仅对标列批与编码执行。实际复用需 Rust/C++ 绑定、内存归属、取消、符号与发布链管理；还需另行验证 MO 类型、NULL、排序、方言、事务和权限，不由列批格式自动获得。 |
| Rust 向量化执行 Apache DataFusion | [官方介绍][datafusion-intro]明确 Rust + Arrow、向量化多线程流式执行、可嵌入扩展和 Apache-2.0；同页 MSRV 策略跟随最近稳定版。[Apache-2.0 许可证][datafusion-license] | 只作为执行器接入实验候选，不承担提交权威。引入需承担 Arrow 表示转换、表达式/计划适配、异步运行时、传递依赖与较快工具链升级成本；预算、取消、spill、MO 语义和快照读写必须逐项验收。 |
| 独立日志与物化 Neon | [官方架构][neon-architecture]以 safekeeper WAL quorum 定义提交，pageserver 异步重建指定 LSN 页面，对象存储保存历史。[Apache-2.0][neon-license] | 仅在未来确有计算/存储独立弹性需求时评估。需要 safekeeper、pageserver、对象存储、控制面、保留/GC 与恢复运维，且现有设计耦合 PostgreSQL WAL/页面；不能嫁接到 redb 后仍默认语义成立。其 WAL quorum 不得再与另一独立提交 ACK 叠加。 |
| 共识核心 raft-rs | [官方设计][raft-rs]只提供 Consensus Module，Log、State Machine、Transport 仍需自行实现，还涉及 rust-protobuf/Prost 选择。[Apache-2.0][raft-rs-license] | 仅是未来副本协议候选，不是 LogService 成品。需要自行验证持久化顺序、快照、成员变更、应用水位、fencing、传输与升级；当前不创建空共识接口。 |

实际引入任何候选时，必须锁定确切版本，复核完整传递依赖、native 组件、Rust/Go 工具链、发布产物及 `NOTICE`。本表许可证结论不替代该版本审计。

### D1：当前单写许可与 MO 锁等待/死锁处理

1. **场景约束。** 当前一个数据目录只有单写事务，读快照可并发；未来多分片 owner 内需要多写者冲突处理，跨 owner 还需恢复和 fencing。本轮保留单机范围，不把立即冲突扩展成分布式锁服务。
2. **MO 固定机制。** [local lock table][mo-lock]按事务获取锁、登记 waiter、唤醒后重取并核对事务 ID；[waiter][mo-waiter]处理通知与超时竞态；[deadlock detector][mo-deadlock]根据等待图中止选中事务。它们解决多写者并发、可取消等待和循环等待，不是单纯互斥锁。
3. **取舍与理由。** 当前**保留** `Engine.writing + Permit` 立即 1205，因为实现只有一个写者，源码没有可形成锁等待环的路径；增加等待图没有当前正确性收益。MO 的锁所有权、唤醒重验、取消和死锁恢复属于未来必须保留的能力，**不沿用**的仅是当前单写者替代实现。没有基准或故障证据证明 MO 锁服务是历史负担；其等待与恢复成本在未来多写者实验中测量。
4. **场景匹配候选。** TiKV Percolator 的持久锁及 primary 状态解析适合未来分布式事务，许可证与依赖成本见候选表；PostgreSQL 文档可帮助区分锁等待与 SSI 序列化失败。两者都不是当前进程内 `AtomicBool` 的替换依赖。
5. **本项目边界。** 现在保留进程内许可，错误文案中的 retry 不构成 replay 承诺。未来先在每个分片 owner 定义锁键、事务 ID、持有期、等待/取消和持久化，再接入跨片恢复；`Permit`、redb 文件锁和 gateway 连接号不得硬编码为全局锁或 owner 身份。多写者到来时可以替换准入实现，目录/行/索引仍共用一个分片提交权威。
6. **验证与失败条件。** 当前运行双会话竞争和提交后新快照可见测试；断连释放只核对了测试源，本轮未执行真实客户端断连用例。未来必须注入锁持有者崩溃、通知/超时同时发生、等待环、重复锁请求和 owner 切换；出现写者饥饿无界、超时后仍误写、旧 owner 获锁、死锁无法解析或锁状态与提交记录分歧即失败。只测互斥成功不能验收 MO 锁兼容。

### D2：持久事务身份、durable decision 与 unknown

1. **场景约束。** 当前没有自动写入 replay 或跨分片事务，会话句柄足以管理本机生命周期；未来自动重试、协调者恢复和客户端重连要求稳定身份与可查询提交事实。
2. **MO 固定机制。** [operator][mo-snapshot]要求事务 ID 并携带 SnapshotTS；[错误分类][mo-unknown]独立定义 `ErrTxnUnknown=20638` 及重试类别；[恢复路径][mo-recovery]根据持久 Prepared/Committing 状态继续解析。它们解决“请求失联后如何依据事实恢复”，不等同于错误字符串。
3. **取舍与理由。** 当前**保留**提交错误转 fatal unknown、停用并重开对账的保守策略；**未实现**稳定持久事务/请求 ID、对外机器 unknown 分类、durable decision 查询和幂等 replay。当前没有自动重试调用方，提前新增持久协议没有可验收消费者，因此**待验证**其记录格式和承载位置。现有通用 1105 不是 MO 完整事务恢复兼容。
4. **场景匹配候选。** TiKV primary lock/write record 是“提交事实可由权威记录解析”的分布式候选；raft-rs 只能复制该记录，不能自行定义事务结果。二者许可证与集成成本见候选表。SQLite/redb 的本地事务句柄不能替代跨请求业务幂等键。
5. **本项目边界。** 在启用自动 replay、跨片 prepare 或对外恢复 API 的同一能力块中引入稳定事务/请求身份、持久 decision 与去重记录，并让 ID 贯穿写集、prepare、日志、响应和自主序号关联信息。每个事务只能有一个全局 decision 权威：采用 TiKV 类 primary 记录时，不再叠加未经原子证明的独立协调者 decision；采用协调者 2PC 时，分片 Raft 只复制参与者/决策记录，不另判全局提交。当前不为未来协议硬编码连接号或错误文本匹配。
6. **验证与失败条件。** 在 durable apply 前、apply 后响应前、decision 持久后参与者完成前分别注入崩溃，重放同一请求并重启协调者/参与者。重复产生业务写、把已提交报成回滚、把 unknown 当确定失败自动重放、无法从权威记录判定结果，均失败。当前只核对 fatal/重开代码路径并运行进程强杀恢复；commit 错误注入、持久身份、对外 unknown 分类、上述恢复 API 与 replay 均未实现或未验证。

### D3：`sequences.redb` 自主提交与 MO incrservice

1. **场景约束。** 自增分配必须并发安全、允许空洞，同一序号对象内已分配值不因业务回滚复用，对象 ID 不重用；未来迁移、复制、备份和旧 owner fencing 仍须保持高水位。`TRUNCATE` 通过新对象代际重置，不属于故障回退。
2. **MO 固定机制。** [incrservice SQL store][mo-sequence]通过 `ExecTxn`、`SELECT ... FOR UPDATE`、等待 committed logtail 应用、条件更新 offset 和 orphan/冲突重试分配区间，解决并发区间分配、可见水位及失效事务处理问题。它不是一条可以脱离事务 owner 理解的普通 `UPDATE counter`。
3. **取舍与理由。** 当前**保留**独立 Immediate sidecar，因为业务写事务独占 redb writer，序号又必须跨业务回滚保留；现有身份校验能发现错配文件，空洞和不复用已有明确实现。**不沿用** MO 区间缓存和服务调用链属于当前最小实现选择，其性能与恢复成本没有对比测量，不能称为历史负担。同身份旧快照回退、两文件同恢复点和分布式高水位迁移仍是**待验证/未实现**。
4. **场景匹配候选。** PostgreSQL 的 `nextval` 非事务回滚及空洞语义是单机行为参照；MO incrservice 是并发区间与恢复水位参照。两者均按候选表作为语义来源，当前不引入 PostgreSQL 或新序号服务。
5. **本项目边界。** 保留 `next_object` 和 `object/slot` 稳定身份，主库与 sidecar 必须作为同一恢复单元。未来可以让高水位随对象所在分片的复制状态迁移，或由唯一分配 owner 持久分配区间；缓存只能改变空洞分布和性能。不得从各分片相同初值独立发号，不得只复制业务文件、意外重置同一对象高水位或把序号与主事务伪装成原子回滚。`TRUNCATE` 的新对象代际及主库原子性必须保留。序号 sidecar 的自主提交不能推广为普通目录或跨片 decision 模式。
6. **验证与失败条件。** 当前运行回滚、重开、`TRUNCATE` 新代际、进程强杀后不复用及部分序号元数据校验测试。未来注入序号提交成功/主库失败、主库成功/响应丢失、两文件异点恢复、旧 owner 发号和缓存耗尽；同一对象代际内复用已分配值、复用对象 ID、显式重置未形成新代际、同身份旧副本继续发号或备份恢复后倒退均失败。当前未做断电、在线备份、分片迁移和序号缓存验收。

### D4：redb Immediate/COW 与独立 WAL/LogService

1. **场景约束。** 当前需要单文件目录/行/索引原子提交与本地恢复；未来需要副本持久、日志应用、可见性水位、快照和成员变更。两类持久保证分别验收。
2. **MO 固定机制。** [TAE group committer][mo-groupcommit]批量调用 `client.Append`；[LogService `store.propose/append`][mo-logservice]经 Dragonboat `SyncPropose`、处理租约并返回 LSN。该路径解决复制日志持久、append 顺序、writer lease 和后续 replay，不能简化成普通文件 append。
3. **取舍与理由。** 当前**保留** redb Immediate/COW，因为它已经覆盖本地原子发布且不需要网络 quorum；**不沿用**完整 MO LogService 是当前单机部署边界，没有证据把它判为历史负担。MO 的复制、租约、截断和恢复职责在未来分布式阶段必须重新安置。独立 WAL 是否改善当前延迟/吞吐为**待验证**，不能由顺序 I/O 概念直接推定。
4. **场景匹配候选。** SQLite WAL 只匹配本地持久化，并增加 checkpoint/WAL 文件管理；Neon 匹配云端独立日志与物化分层；raft-rs 只匹配共识核心。三者场景和成本见候选表，均不在本轮接入。
5. **本项目边界。** 当前提交成功明确限定为 redb 本地 Immediate 契约，`SYNCCOMMIT` 只作新快照屏障。未来分片可以继续使用 redb 作为本地状态机存储，但复制日志、全局事务 decision、应用位点和可见位点必须分别记录；提交 ACK 由选定的唯一持久协议给出。Neon 类 WAL quorum 与分片 Raft 不得各自返回独立提交成功，SQLite WAL 也不得被当作共享复制日志。暂不创建通用日志 trait，实际复制实现出现时再抽取最小接口。
6. **验证与失败条件。** 本地替换前必须在相同持久级别下比较延迟、写放大、长读者、checkpoint、备份与恢复，并注入磁盘满、短写、fsync 中途和断电。分布式启用前注入 quorum 丢失、日志已持久未应用、快照安装、截断和旧 owner；任何未满足所选持久条件却返回成功、已确认提交在约定故障模型内丢失、读取越过应用水位或双提交权威分歧均失败。本轮仅通过进程强杀恢复，以上文件系统与复制故障未验证。

### D5：单进程合并与 CN/TN/LogService 部署边界

1. **场景约束。** 当前本地启动只要求一个数据目录 owner，合并进程减少当前部署与调用路径；未来计算扩展、数据分片、复制恢复和运维能力仍需完整交付。
2. **MO 固定机制。** [CN server][mo-cn]装配事务客户端与锁服务，[TN factory][mo-tn]配置 WAL、checkpoint、GC、merge 和 logtail，[LogService][mo-logservice]承担复制 append 与 lease；既有[拓扑评估](../archive/2026-12-17/mo-reuse-and-topology-assessment.md#4-mo-三类服务实际做什么)记录了这些调用链。它们说明三类服务各自拥有实质职责，不能只按进程数量评价。
3. **取舍与理由。** 当前**保留** Go 协议入口与 Rust 内核的单进程合并，Rust 内仍分离查询、事务目录和持久提交职责。**不沿用** MO 的固定进程划分是当前部署选择，不是删除 CN 计算、TN 存储或 LogService 持久/控制职责。仓库没有相同负载下的 RSS、CPU、延迟或运维对照，独立服务的净成本与收益均为 **Unverified**；本记录不将其称为历史包袱。
4. **场景匹配候选。** TiKV Multi-Raft 提供分片存储与复制共同部署参照；Neon 提供独立 WAL/物化职责参照；raft-rs 只是共同或独立部署均可使用的共识组件。它们只支持拓扑设计，不证明任何一种部署在本项目更快或许可证/依赖成本已消失。
5. **本项目边界。** ADR 0002 的职责表保持权威：本地直接调用，集群优先实验分片 owner 与复制日志共同部署，独立共享日志只在计算/持久化独立扩缩容或恢复指标证明收益后采用。逻辑 catalog、事务 decision、复制日志、应用和元数据 owner 必须明确，不能硬编码“一个进程永远足够”或“每职责一个微服务”。两种拓扑都保留备份、PITR、CDC、监控、升级、故障恢复与安全回收水位。
6. **验证与失败条件。** 拓扑定案前，在相同 SQL、持久性、副本数与故障模型下测量资源、延迟、吞吐、恢复时间和运维步骤，并演练旧 owner、网络分区、成员变更、迁移、PITR 与日志回收。只减少进程数却丢失任一对外能力、以本地 fsync 代替 quorum、派生目录可独立分歧或恢复依赖人工猜测，均失败。当前没有任何分布式部署或对照性能验收。

### D6：隔离级别报告与真实并发模型

1. **场景约束。** 当前写事务由唯一许可串行化，读事务使用本地快照；未来需要多写者及 MO 隔离级别、冲突和重试行为，不能用变量名称替代并发历史正确性。
2. **MO 固定机制。** [operator][mo-snapshot]携带 SnapshotTS，[RC 提交路径][mo-apply]等待 CommitTS 对应 logtail 应用后 unlock，说明快照、提交时间戳和可见水位共同构成隔离行为。本文只据此确认这些机制存在，未从两行代码推定 MO 全部隔离矩阵。
3. **取舍与理由。** 当前**保留**固定 `SERIALIZABLE` 报告，并限定为“单写者 + 快照”的现有模式；当前窄测只验证部分可见性，没有形式化或可枚举的完整历史证明。MO 的多写者 RC、快照和重试矩阵**未实现、Unverified**。不把 Snapshot Isolation、SSI 和“只有一个写者”混为同一算法，也不为对齐变量而提前宣称全部级别。
4. **场景匹配候选。** PostgreSQL 18 文档清楚区分 RC 每语句快照、Repeatable Read 的 SI 与 Serializable 的 SSI，并要求处理序列化失败；这是语义与测试设计参照，许可证和完整服务器成本见候选表。TiKV 文档可提供分布式 SI/锁冲突参照，但不能替代 MO 差分。
5. **本项目边界。** 保留 `View::{Read,Write}` 作为读己之写与快照边界，会话变量继续真实报告当前模式。未来引入级别时，同时定义快照获取点、读写冲突、唯一约束、谓词/范围、错误分类、重试与提交可见性；路由缓存和 follower read 必须携带同一读水位。不得让执行引擎、存储组件或 SQL 变量各自决定隔离语义。
6. **验证与失败条件。** 先固定 MO 同版本并发历史 oracle，覆盖 dirty/non-repeatable/phantom、读写与写写环、唯一键、DDL、回滚和断连，再对本项目重放并比较可见结果及允许错误。报告某级别却出现其禁止的异常、静默接受未实现 `SET`、超时后双写或 follower 返回不满足水位的数据均失败。当前没有完整 MO 并发历史或 SSI 验收。

### D7：行执行/redb 与向量化执行、未来列式存储

1. **场景约束。** 当前优先完整 SQL 语义与有界单机执行，未来还要分析型列批、并行、spill、不可变段和分布式快照读取。执行表示与持久格式分别决策，不能因使用向量库就推定事务能力。
2. **MO 固定机制。** [MO `Batch`][mo-batch]以列名和 `[]*vector.Vector` 作为计算层传输单位；[MO `Vector`][mo-vector]保存类型、定长数据/变长区域、长度与 null bitmap，并有 flat/constant/dictionary 类别。它解决列批数据流和按列执行表示；源码中的 off-heap/mpool 也要求明确内存 owner。
3. **取舍与理由。** 当前代码事实是 `Row=Vec<Cell>`、`Cell` 标量枚举，结果/扫描预算为 4/16 MiB，JOIN/GROUP 等有显式预算（`crates/kernel/src/types.rs:7-8,46-63`、`query.rs`、`join.rs`、`aggregate.rs`）。当前**保留**该形态用于已有 SQL 块，**未实现**列式、向量化或 spill 执行器，也未实现列式段/compaction。没有实测说明全面换引擎的收益；MO 的列批及内存所有权设计应保留为迁移依据，源码中的 `FIXME` 只作为局部待查项，不能外推为整个 MO 执行器是历史负担。
4. **场景匹配候选。** DuckDB Vector/DataChunk 匹配固定大小列批和多种向量编码；DataFusion 匹配 Rust/Arrow 流式执行与可扩展计划。二者许可证、依赖和升级成本见候选表；它们只参与执行实验，不承担 redb 替换、MO 事务 decision、目录或权限权威。
5. **本项目边界。** 不在本轮新增执行框架。出现实际分析负载后，以一个可对照的扫描/表达式/聚合路径做列批实验，保持同一 `Cell` 外部语义、快照、权限、取消和预算，再按差分结果决定增量迁移范围。存储侧另以 MVCC 增量 + 不可变列段实验决定格式，统一保留/GC 水位；不把 `MAX_RESULT` 当工作集上限，不把 redb 表句柄泄漏进计划协议，也不让 DataFusion/DuckDB 默认类型规则覆盖 MO 语义。
6. **验证与失败条件。** 候选实验使用同一 SQL/数据/快照，覆盖 NULL、decimal、时间、字符集、向量、JOIN/GROUP 顺序、权限撤销、取消、超过内存和 spill/恢复；比较结果、错误、元数据、峰值内存与延迟。任何静默类型/NULL/排序差异、绕过快照或权限、预算只计部分 native/Arrow 内存、执行引擎独立提交数据均失败。未通过差分与资源门禁则不引入大型依赖；当前没有列批或引擎对照运行结果。

### 协议组合的硬边界

- **每个分片一个持久提交权威，每个跨片事务一个全局 decision 权威。** 参与者 Raft 复制、primary 事务记录和协调者 durable decision 按所选协议明确分工，不允许两个组件独立判断最终提交。
- **持久、应用和可见分别验证。** Neon 的 WAL quorum、TiKV 的 Multi-Raft 或 raft-rs 的日志复制都不能绕过状态机应用水位；读取必须等待、转发或明确失败。
- **组件职责可以迁移，外部语义不能由组件默认值决定。** SQL 方言、隔离、序号、权限、运维和恢复由本项目验收；执行引擎与 KV/日志组件不能各建一套提交路径。
- **未定项保持未定。** 时间戳/快照分配、锁模式、共识库、placement/lease/epoch、跨片 decision 承载、序号缓存与最终部署拓扑都需真实能力块实验后另补定案，不为填表预选。

## 未来未定与实施门禁

隔离级别与锁模式、时间戳/快照分配、副本协议、placement/lease/epoch 格式、跨分片协调记录位置、未决恢复 API、自动重试身份与序号缓存策略均未选择。对应工作只能在实际能力块中定案，至少先通过旧 owner 写入、迁移、协调者/参与者中断、重复请求、unknown、日志已持久未应用、序号回退与备份恢复测试。本轮不提前实现这些协议。

**代码调整结论：无。** 当前没有发现会阻断上述演进的实现；固定文件路径、内存许可和序号 sidecar 都是已界定的未来替换点。下一轮 SQL 能力块仍可沿用现有事务底座；触及自动重试、外部备份、分片、复制或多 owner 时，本记录中的相应门禁转为必须完成的同块工作，不能延后成空接口或口头兼容。

## 审查证据与验证边界

初轮读取了上述生产代码及 `crates/kernel/tests/autocommit.rs`、`explicit_ddl.rs`、`local_sql.rs`、`internal/gateway/autocommit_test.go`、`internal/kernel/recovery_test.go`。本轮补充读取 `sequence_column_positions.rs`、候选官方设计/许可证，并在当前 HEAD 重核 `engine.rs`、`sequences.rs`、`storage.rs`、`types.rs` 与执行预算。测试源审查本身不计运行验证。

本轮实际运行：

1. `cargo test --locked -p mors-kernel --test autocommit --test sequence_column_positions -- --nocapture`：`autocommit` 4 项通过，`sequence_column_positions` 2 项通过、1 项既有条件忽略，共 **6 通过 / 0 失败 / 1 忽略**。忽略项为需要 `MORS_OLD_BINARY` 的 v58 reader 测试，本次未提供旧二进制，未验收该兼容性。
2. 按 `Makefile` 的 `NATIVE_ID` 方式注入当前 release archive/header 摘要，运行 `go test ./internal/kernel -run '^TestSQLProcessCrashRecovery$' -count=1 -v`：`TestSQLProcessCrashRecovery` 的 `partial`、`precommit`、`committed` 三阶段全部通过，Go 命令退出 0。该测试杀死真实 SQL/native worker 后重开，检查行、目录、类型、索引和序号不复用。
3. 对五份修改文档执行引用与本地目标检查，`missing_refs=[]`、`unused_refs=[]`，`git diff --check` 通过。

这些结果只覆盖当前源码的指定会话、1205、回滚/重开、序号元数据和进程崩溃路径。没有执行真实客户端断连测试、commit 错误注入、持久事务身份/unknown replay、完整 MO 并发历史、多写者等待/死锁、磁盘满、短写、fsync 中途故障、断电、在线备份、分片/复制/quorum、列批引擎或拓扑性能实验；这些项目在对应决策中保持未实现或未验证。

本轮没有修改产品代码、官方 case/expected/tester，没有运行全仓检查、官方全量或历史 case 清单，没有触碰 MO 容器、部署或分布式实现；测试只写 Cargo/Go 既有构建缓存及临时目录，未清理 `target`。

[mo-txn-session]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/txn.go#L265-L359
[mo-snapshot]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L661-L694
[mo-apply]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L1438-L1493
[mo-lock]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/lockservice/lock_table_local.go#L81-L183
[mo-deadlock]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/lockservice/deadlock.go#L50-L165
[mo-waiter]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/lockservice/waiter.go#L203-L243
[mo-unknown]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/common/moerr/error.go#L235-L250
[mo-commit]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/service/service_cn_handler.go#L260-L350
[mo-recovery]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/service/service_recovery.go#L24-L176
[mo-term]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/hakeeper/rsm.go#L390-L410
[mo-epoch]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/hakeeper/checkers/logservice/parse.go#L214-L233
[mo-sequence]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/incrservice/store_sql.go#L93-L245
[redb-read]: https://docs.rs/redb/4.5.0/redb/trait.ReadableDatabase.html#tymethod.begin_read
[redb-concurrency]: https://docs.rs/redb/4.5.0/redb/enum.ConcurrencyMode.html
[redb-commit]: https://docs.rs/redb/4.5.0/redb/struct.WriteTransaction.html#method.commit
[redb-cow]: https://docs.rs/crate/redb/4.5.0/source/src/lib.rs#L23
[redb-commit-source]: https://docs.rs/crate/redb/4.5.0/source/src/transactions.rs#L1494-L1553
[redb-license]: https://docs.rs/crate/redb/4.5.0/source/Cargo.toml#L40-L45
[sqlite-wal]: https://sqlite.org/wal.html
[sqlite-license]: https://sqlite.org/copyright.html
[pg-isolation]: https://www.postgresql.org/docs/18/transaction-iso.html
[pg-sequence]: https://www.postgresql.org/docs/18/functions-sequence.html
[pg-license]: https://github.com/postgres/postgres/blob/REL_18_0/COPYRIGHT
[tikv-percolator]: https://tikv.org/deep-dive/distributed-transaction/percolator/
[tikv-multiraft]: https://tikv.org/deep-dive/scalability/multi-raft/
[tikv-license]: https://github.com/tikv/tikv/blob/master/LICENSE
[duckdb-vector]: https://duckdb.org/docs/2.0/internals/vector.html
[duckdb-license]: https://github.com/duckdb/duckdb/blob/main/LICENSE
[datafusion-intro]: https://datafusion.apache.org/user-guide/introduction.html
[datafusion-license]: https://github.com/apache/datafusion/blob/main/LICENSE.txt
[neon-architecture]: https://neon.com/docs/introduction/architecture-overview
[neon-license]: https://github.com/neondatabase/neon/blob/main/LICENSE
[raft-rs]: https://github.com/tikv/raft-rs#design
[raft-rs-license]: https://github.com/tikv/raft-rs/blob/master/LICENSE
[mo-groupcommit]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/tae/logstore/driver/logservicedriver/group_committer.go#L65-L119
[mo-logservice]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/logservice/store.go#L679-L759
[mo-cn]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/cnservice/server.go#L794-L812
[mo-tn]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/tnservice/factory.go#L213-L239
[mo-batch]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/batch/types.go#L36-L59
[mo-vector]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/container/vector/vector.go#L35-L95
[raft]: https://raft.github.io/raft.pdf
