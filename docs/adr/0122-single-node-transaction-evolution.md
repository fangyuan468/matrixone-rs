# ADR 0122：单机事务存储边界与分布式演进禁区

日期：2026-11-14。状态：有界审查结论；接续 ADR 0002、0003、0004、0007、0014、0060、0095，不改变现有实现。

## 范围与结论

审查基线为 `6ea14408b62e1f772ceeb29966d2a9406b3e0b5d`，MO 源码固定为 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb`。本记录区分已有实现、已有设计约束和未来未定，不把目标架构、MO 或 redb 的能力写成本仓库已有能力。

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

**已有实现。** `Engine` 打开同目录下固定的 `mors.redb`，`Sequences` 按需打开 `sequences.redb`，使用独立 `Mutex<Database>` 和 Immediate 自主提交（`engine.rs:90-96`、`crates/kernel/src/sequences.rs:33-55,78-127`）。序号在业务行前提交；主事务失败、回滚、断连或崩溃后允许空洞，已分配值和对象 ID 不重用（`sequences.rs:128-183,190-293`）。回滚建表可留下不可达对象。

主库 FORMAT 保存 sidecar 随机身份，schema 保存全局分配的 sequence object，计数器键为 `object/slot`；`next_object` 全库递增。身份校验能发现拿错文件，不能发现同身份旧快照回退；当前备份必须保留同一恢复点的两个文件，在线备份尚未支持（ADR 0004）。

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
8. **序号保留空洞和不重用。** 分片或缓存优化只能改变分配效率，不能重置高水位、复用旧对象 ID、让同身份旧副本继续发号，或伪造主事务与序号的原子回滚。

## 允许保留的单机内部实现

| 机制 | 当前允许的含义 | 分布式启用前的替换/包裹边界 |
|---|---|---|
| `Engine.writing` + `Permit` | 单主库写准入、立即 1205、会话生命周期 | 分片 owner 的冲突/锁协议；不能作为跨节点互斥 |
| redb `SingleWriter` + Immediate COW | 本地目录独占、单文件原子持久提交和恢复 | 分片本地存储可继续复用；提交 ACK 另由复制/持久协议证明 |
| `View::{Read,Write}` | 本地快照和读己之写 | 远程快照、目录版本、owner epoch 和应用水位 |
| `Mutex`/`RwLock`/Registry/取消 `AtomicBool` | 本机句柄、会话和临界区生命周期 | 节点内继续可用；不能承担分布式锁、owner 或取消证明 |
| `cache_epoch`/临时对象代际/`stopped` | 缓存失效、会话对象隔离、本机 fatal 闩锁 | 不能持久化为 leader epoch 或全局事务状态 |
| `sequences.redb` + 序号 `Mutex` | 单机自主提交、允许空洞、不重用 | 随分片复制高水位并 fence，或换成等价持久分配协议 |
| 单机 `SYNCCOMMIT` 快照屏障 | 证明新本地快照包含此前已提交内容 | 多节点读水位/混合时间戳协议另行设计 |

## 未来未定与实施门禁

隔离级别与锁模式、时间戳/快照分配、副本协议、placement/lease/epoch 格式、跨分片协调记录位置、未决恢复 API、自动重试身份与序号缓存策略均未选择。对应工作只能在实际能力块中定案，至少先通过旧 owner 写入、迁移、协调者/参与者中断、重复请求、unknown、日志已持久未应用、序号回退与备份恢复测试。本轮不提前实现这些协议。

**代码调整结论：无。** 当前没有发现会阻断上述演进的实现；固定文件路径、内存许可和序号 sidecar 都是已界定的未来替换点。下一轮 SQL 能力块仍可沿用现有事务底座；触及自动重试、外部备份、分片、复制或多 owner 时，本记录中的相应门禁转为必须完成的同块工作，不能延后成空接口或口头兼容。

## 审查证据与验证边界

本轮读取了上述生产代码及 `crates/kernel/tests/autocommit.rs`、`explicit_ddl.rs`、`local_sql.rs`、`internal/gateway/autocommit_test.go`、`internal/kernel/recovery_test.go`。这些测试源覆盖会话边界、快照、1205、DDL/索引共同提交、断连释放、进程强杀恢复和序号不重用；本轮没有把它们重新执行为新证据。进程强杀也不等于磁盘满、短写、fsync 中途故障、断电或 quorum 故障验收。

本轮只做静态审查和文档差异检查，没有修改官方 case/expected/tester，没有运行全仓检查、官方全量或历史 case 清单，没有触碰 MO 容器、target、部署或分布式实现。

[mo-txn-session]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/frontend/txn.go#L265-L359
[mo-snapshot]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L672-L694
[mo-apply]: https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L1449-L1493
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
[raft]: https://raft.github.io/raft.pdf
