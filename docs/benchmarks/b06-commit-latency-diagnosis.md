# B-06 提交与并发读尾延迟诊断

32 连接下，独立 INSERT 的最慢 1% 主要等 ID 高水位辅助锁，热点 UPDATE 主要等逻辑行锁，混跑点读主要等同步提交关闭的读门。独立和混跑 UPDATE 都有可重复的提交 mutex 排队。建议 B-06 实施轮先复用持久化的行 ID 与事务 ID 号段，以独立 INSERT 验证能否减少辅助同步和等待。外部 I/O 与采集负担影响了分位数，收益留给同等持久性的前后对照验证。


## 版本与测量边界

基线 `2bf1b2da24861900715d9128d6a1aca811545f23`，源码 tree `d7b0504f6dfd8ca863a147e3518250a65f457786`。与 B-05 交付 `f70d18d6` 之间只有文档改动。B-05 的客户端、服务、脚本和逐轮表原件从主仓 `target/a04-b05/` 复制至工作树 `target/b06/archive/`。归档服务和客户端分别为 `81f32f2706822904cf0d5d1c2b077b015114999885de9ef0759c0002951f21fe` 和 `e8ade346dc7cbbf9cb4fb21c3df18e6fda3814b80aeff0127039c3077029b536`，与原清单相符。B-05 同版混合吞吐的最高值比最低值高约 48%（1 连接）和 37%（32 连接）。B-05 单连接 8 笔 UPDATE、INSERT 各有 16、24 次 WAL 同步，多连接有 RocksDB 合并同步，strace 使固定工作量整轮用时约为未追踪的 1.4–2 倍。 [B-05 报告](a04-b05.md#b-05)

本轮两个服务均用当前基线、Rust 1.97.1、Go 1.25.7、`make build`、`RUSTFLAGS=-C link-arg=-fuse-ld=lld`，保留 release thin LTO 和 1 个 codegen unit。诊断版临时应用 `target/b06/probes.patch`。服务端启动前后核对 Linux arm64 二进制路径、PID 1 和 SHA-256，追踪轮 PID 1 为 strace。构建镜像 ID、工具链、运行镜像摘要、每轮实启路径和资源配置保存在 `base-environment.txt`、`build-*.log`、各套件 `environment.json` 与逐轮 `*.metadata`。

| 冻结产物 | SHA-256 |
|---|---|
| 普通服务 | `a0c7c083062711b5db1dd78797781f9332fddde25b1f31c764acb9ef561bfc8e` |
| 诊断服务 | `703ded2c1ee7e5ef2d1435fc3a927c1002e08c3b3dd95e4b3f24150e5e6c1c9e` |
| 全量驱动 | `58916f0b56923b9725d0534ff828b8e5a0beecb40ad9562b7805e7f6d2a6f1d5` |
| 低采样驱动 | `733386a6e14a3a14aea9de876936ee82e16e78850ea0f77c812d0052c9149608` |

复用专用 `colima-a04-b05` Linux VM，修正已失效的宿主工作树挂载并重新填充构建缓存。服务和客户端分别固定 vCPU 0–1 和 2–3，均限 2 核。服务限 3 GiB，驱动限 512 MiB，二者无 swap。每轮使用专用 Docker 内部网络、专用卷里的新合成库，数据库卷在 VM 的 ext4 数据盘。性能轮、构建及门禁串行。宿主物理设备共享，保存 `host-iostat.txt` 及 Linux PSI、容器 cgroup 和 I/O 统计，以观察并发实验和其他 I/O 的合计影响。CPU 和 I/O 前后采样包含客户端建连、预热和回读。诊断片段在独立 tmpfs，每条请求结束后由所在 Rust 线程和 Go 连接各写一次。锁内只记单调时钟和线程内存。该代价包含在普通版与诊断版对照中。

每个 worker 一条真实 MySQL 连接，确认 RC 和 autocommit，预热 16 次点读。每轮初始 2,048 行。点读每连接固定随机种子，混跑约 25% 为独立键 UPDATE，其余为点读。负载包含 1、8、32 连接的纯读、独立 UPDATE、INSERT 和混跑，32 连接热点 UPDATE，以及单独控制时序的三连接写门实验。停止条件只禁止发起新请求，已发请求等到返回或超时。客户端默认不重试，可能已提交的写传输失败以及服务报告的未知结果均计为未知。成功吞吐用成功数除以开始到最后请求收尾的时长。每轮回读行数、更新总和、主键范围、每个更新键的实际值，INSERT 逐键核对。失败保留 MySQL 错误码与 SQLSTATE 或传输错误文本。

## 同请求测量

用 SQL 注释携带驱动握手取得的 MySQL 连接号及每连接测量序号。普通版和诊断版从驱动接收同样的请求。Go 网关输出实际协议连接号以复核，Rust bridge 将标签与当前线程的阶段记录关联。每轮库和进程独立，join 键为轮次、连接号、请求序号。客户端窗口从发送调用前到解码及断言结束。网关窗口为 `HandleQuery` 进入到结果返回给协议层，内核窗口为 bridge `Execute` 分支处理。从 Rust 窗口到 Go 窗口的差值含桥接、取消监听收尾、网关结果处理和 Rust 探针写出。客户端余量包含网络、线程调度、协议编解码及网关窗口之外的服务处理。

计算时将同请求的时间轴在阶段起止点切开。重叠时以具体等待和调用优先，再计外层剩余持锁或执行。所有阶段与未解释时间之和精确等于该请求的客户端时间。最慢 1% 取成功样本按客户端时间排序的最后 `ceil(N/100)` 条，p99 附近取排序后 98.5%–99.5% 的区间，正常参照取 45%–55%。表中的阶段比例是该组不重叠阶段总时长除以同组客户端总时长，分位数用 nearest-rank。单一阶段的分位数不参与加和。读门、提交锁及辅助锁在**不同请求**之间的区间重合单独保存，仅用于检查等待期间哪个锁处于持有状态。

| 机制 | 边界 |
| --- | --- |
| MySQL 到 Rust | COM_QUERY 进入 `HandleQuery`，`Session.execute` 经 cgo 进入 bridge 的 `Request::Execute`，再到内核 `Session::execute`。普通 SQL 路径经过会话、权限和真实读写执行。 [网关](../../internal/gateway/server.go) · [ABI 调用](../../internal/kernel/database.go) · [bridge](../../crates/bridge/src/database.rs) |
| 写准入、行锁 | `write_wait` 区分共享与独占，以准入和开写事务分段，另记录 `write_nowait`。逻辑意向、独占、行和范围锁由 `row_locks::acquire` 记录。引擎准入和 RocksDB 写 lease 获取各自计时。 [Engine](../../crates/kernel/src/engine.rs) · [逻辑锁](../../crates/kernel/src/engine/row_locks.rs) · [存储 lease](../../crates/kernel/src/rocks.rs) |
| ID | `column_reserve_ids_up_to` 按行、块、事务、代际 ID 记录，分开辅助互斥等待、持锁准备、同步批写调用及首次初始化。常规事务通过 `reserve_column_ids_in` 预留指定数量。 [对象 ID](../../crates/kernel/src/object_ids.rs) · [辅助写](../../crates/kernel/src/rocks/column_space.rs) |
| 提交 | `with_commit_lock` 内先检查可见性，列存 `publish_in_with_unknown` 在同一锁内准备水位、事务结果和业务行批，再进入 `commit_locked_with_unknown`。分开锁等待、发布准备、业务批次、等待读门和同步 native 调用。 [提交](../../crates/kernel/src/rocks.rs) · [列存发布](../../crates/kernel/src/storage/column_engine/mvcc.rs) |
| 读快照 | `Visibility::read` 先过总门，再等读者门。共享写事务内的 `try_read` 不等读者门。统计关闭读门的等待及闭合持有，快照内分开 `column_protection`、RocksDB snapshot 和读水位登记，已有快照上的 SELECT 单列。 [读门](../../crates/kernel/src/rocks/visibility.rs) · [读事务](../../crates/kernel/src/rocks.rs) · [SELECT](../../crates/kernel/src/engine.rs) |


## 主矩阵与同版噪声

58 轮包括 54 轮常规负载和 4 轮三连接控制实验。常规轮共 2,478,423 次请求、622,215 次成功提交，测量期无错误、取消、超时或未知结果，各轮读回通过。每条测量连接至少完成 164 次请求。普通与诊断版的逐轮 P50、P95、P99、尾部样本量、吞吐、成功提交、错误、每连接进展和资源增量均由原始记录复算，详见 `target/b06/matrix/rounds.tsv`。请求总数按轮次和操作加总 `rounds.tsv` 的 `attempts`，并逐轮对照原始 JSON 的请求样本。成功提交按轮次取一次 `commits`，混跑读写两行共用该值。四轮写门控制实验单列于下文。诊断常规轮 933,576 个标签全部关联到 Go 和 Rust，两个端点状态一致，无丢失片段。主矩阵常规轮服务器的 CPU 限流计数增量为零。

| A/A 轮次 | 1 连接总操作/s | 1 连接读 / 写 P99 ms | 32 连接总操作/s | 32 连接读 / 写 P99 ms |
|---:|---:|---:|---:|---:|
| 1 | 1,386 | 0.375 / 4.707 | 4,319 | 8.556 / 68.049 |
| 2 | 1,481 | 0.301 / 4.743 | 4,387 | 13.932 / 70.762 |
| 3 | 1,451 | 0.303 / 4.320 | 4,371 | 3.239 / 74.076 |
| 4 | 1,443 | 0.298 / 4.391 | 4,297 | 3.314 / 76.906 |

同版峰谷吞吐差为 6.8% 和 2.1%，32 连接读 P99 峰谷相差 4.30 倍。A/A 是主矩阵前段的混跑基线。之后 32 连接普通混跑总吞吐仅约 2,213–2,629/s，设备条件随时间变化。A/A 范围用于描述当时的波动。后续实现验收需要在各重点负载的同一时间段重建 A/A。

1 与 8 连接每个场景各一对。表内单位为 ms。1 连接阶段数据和 8 连接结果也从相同脚本复算，长尾归因以 32 连接重复轮为主。

| 场景与操作 | 1 连接普通 / 诊断 P99 | 8 连接普通 / 诊断 P99 |
|---|---:|---:|
| 纯读 | 0.392 / 0.220 | 2.109 / 2.409 |
| 独立 UPDATE | 8.063 / 6.267 | 34.747 / 58.180 |
| 独立 INSERT | 1.685 / 3.589 | 72.273 / 144.045 |
| 混跑读 | 0.286 / 0.296 | 21.027 / 21.926 |
| 混跑 UPDATE | 5.637 / 4.964 | 92.335 / 71.953 |

以下 32 连接每场景三对，末列对纯读、混跑读计读门等待，对混跑和独立 UPDATE 计发布入口的提交锁等待，对 INSERT 计辅助锁等待，对热点 UPDATE 计逻辑行锁等待。

| 场景 | 轮次 | 操作 | 普通 / 诊断操作数每秒 | 普通 / 诊断 P99 ms | 诊断尾样本 | 等待阶段占最慢 1% 的比例 |
|---|---:|---|---:|---:|---:|---:|
| 纯读 | 1 | read | 15098 / 10986 | 6.313 / 8.950 | 880 / 880 | 0.0% |
| 纯读 | 2 | read | 17215 / 16959 | 4.930 / 4.992 | 1357 / 1357 | 0.0% |
| 纯读 | 3 | read | 15772 / 15814 | 5.604 / 5.468 | 1266 / 1266 | 0.0% |
| 混跑 | 1 | read | 1659 / 1260 | 16.279 / 35.450 | 303 / 303 | 95.7% |
| 混跑 | 2 | read | 1971 / 1912 | 18.994 / 15.790 | 460 / 460 | 86.8% |
| 混跑 | 3 | read | 1650 / 1930 | 21.930 / 16.310 | 528 / 528 | 79.3% |
| 混跑 | 1 | update | 554 / 422 | 365.292 / 781.099 | 102 / 102 | 41.1% |
| 混跑 | 2 | update | 658 / 638 | 167.508 / 300.954 | 154 / 154 | 48.2% |
| 混跑 | 3 | update | 550 / 644 | 188.036 / 224.647 | 177 / 177 | 47.0% |
| 独立 UPDATE | 1 | update | 738 / 798 | 179.109 / 124.008 | 192 / 192 | 42.4% |
| 独立 UPDATE | 2 | update | 666 / 632 | 311.665 / 240.287 | 173 / 173 | 50.2% |
| 独立 UPDATE | 3 | update | 691 / 819 | 159.024 / 159.724 | 212 / 212 | 55.1% |
| 独立 INSERT | 1 | insert | 444 / 227 | 383.578 / 2137.011 | 57 / 57 | 97.3% |
| 独立 INSERT | 2 | insert | 567 / 575 | 289.718 / 354.239 | 139 / 139 | 93.0% |
| 独立 INSERT | 3 | insert | 529 / 497 | 340.763 / 464.558 | 137 / 137 | 93.5% |
| 热点 UPDATE | 1 | update | 342 / 402 | 172.839 / 159.576 | 97 / 97 | 96.3% |
| 热点 UPDATE | 2 | update | 253 / 347 | 2469.350 / 322.360 | 84 / 84 | 97.1% |
| 热点 UPDATE | 3 | update | 344 / 332 | 203.210 / 159.232 | 80 / 80 | 96.9% |

全量诊断的 32 连接纯读首对吞吐减少 27.2%，后两对在 −1.5% 至 +0.3%。INSERT 首对吞吐减少 49.0%，其余两对在 −5.9% 至 +1.3%。INSERT 首对诊断的 VM I/O full 累计增量 14.24 s，普通轮 8.32 s。普通版热点第 2 轮本身也出现 2.47 s 的 P99。每轮 `*.before` / `*.after` 中的 PSI 是整台 VM 的累计资源观测。主矩阵的 INSERT 轮次共享宿主设备单秒峰值为 158–611 MB/s，包含夹具本身的写入。每秒原始记录见 `host-iostat.txt`，按请求窗口复算的设备统计见 `host-io.tsv`。两种版本的差值同时含采集开销和设备波动。

## 同请求归因

中间组、P99 附近和最慢 1% 按同一轮同一操作比较。下表以诊断第 2 轮为例，每列都是同请求时间分割后的组内时间比例。纯读的 P99 附近和尾部主要落在网关与往返余量，混跑读的尾部转到读门。独立 INSERT 在中间组已高度竞争辅助锁。

| 操作与阶段 | 中间组 | P99 附近 | 最慢 1% |
|---|---:|---:|---:|
| 独立 INSERT 辅助锁等 | 92.7% | 96.4% | 93.0% |
| 独立 UPDATE 发布入口提交锁等 | 50.5% | 35.9% | 50.2% |
| 混跑读的读门等 | 32.6% | 60.9% | 86.8% |
| 混跑 UPDATE 发布入口提交锁等 | 54.4% | 45.8% | 48.2% |
| 纯读的网关余量与客户端余量之和 | 93.2% | 93.3% | 92.7% |

- **独立 INSERT** 的三轮尾部有 93.0%–97.3% 用在辅助锁等待。等待时间有 99.8%–99.9% 与其他已关联请求持锁执行辅助同步的时段重合。每个 INSERT 有一次行 ID 和一次事务 ID 预留，路径上各有一次同步调用。独立 UPDATE 只预留事务 ID，尾部辅助锁等待为 8.5%–9.8%。两类操作均未在测量阶段触发高水位初始化。
- **独立与混跑 UPDATE** 在发布入口提交锁等待分别占 42.4%–55.1% 和 41.1%–48.2%。已知发布入口等待期间，与另一个请求的 native 提交调用重合的比例分别为 84.6%–99.2% 和 97.6%–98.7%，发布准备和等待读门关闭的重合比例较小。独立 UPDATE 还有 22.2%–41.1% 落在开写事务的剩余时间，混跑 UPDATE 为 13.6%–26.7%。这段含 native 事务创建，且 `refresh_statement_snapshot` 会直接获取同一提交 mutex 以使两个快照一致。本轮未细拆这次取锁和事务创建，因此发布入口百分比只反映已计量的那次取锁。 [开写与快照刷新](../../crates/kernel/src/rocks.rs)
- **混跑读** 的三轮尾部有 79.3%–95.7% 用在读门，98.6%–99.0% 的等门时间与其他请求的同步 native 提交重合。RocksDB 快照创建和读水位登记在取得读门之后，所占时间很小。纯读没有发生同类阻塞，尾部网关余量 38.6%–39.8%，客户端往返余量 54.1%–54.3%。这些余量尚未拆成协议、任务调度等子阶段。
- **热点 UPDATE** 的三轮尾部有 96.3%–97.1% 用在逻辑行锁，独立键 UPDATE 的这一比例接近零。两轮写门成功实验中，独占者在持锁后约 50–52 ms 排队，后到共享者约 101–109 ms 进入，此后等待约 246–252 ms，独占先获准且三次写入均读回。两轮超时实验中，后到共享者等待约 1,001 ms 后返回 `1205/HY000`，其行未改，两个较早写入已读回。真实 SQL 时序见 `queue.summary`，确定性入队顺序另由现有同步夹具测试覆盖。

`insert-32-diagnostic-2` 的请求 `10022.152` 写入合成键 6931，耗时 3,678.420 ms 并成功返回。它等辅助锁 3,676.092 ms，自身在辅助同步调用中用 1.194 ms。最大一段重合是另一条请求 `10016.183` 的辅助同步调用，覆盖等待中的 3,260.420 ms。内核未解释 0.220 ms，网关和客户端余量各为 0.037 和 0.061 ms。按同轮 `insert-32-diagnostic-2.stages` 的 `B06K` / `B06G` 查两个 ID，等待区间和持有者在 `tail-requests.jsonl` 的 `10022.152` 记录中。

`mixed-32-diagnostic-3` 的成功读 `10022.2199` 耗时 3,894.235 ms，在读门等了 3,889.015 ms。它与写请求 `10020.2154` 的 native 提交区间重合 3,876.848 ms。获得读门后的 RocksDB 快照创建用 0.00125 ms，已有视图上的查询用 0.197 ms。这类极端样本用于解释阻塞路径。复核各轮的 P99 和最慢 1% 组可判断该机制是否重复出现。

## 低采样补对照

用相同服务二进制和相同负载再跑 12 轮。驱动记录全部请求，只给满足 `(sequence + 5 * worker) % 8 == 0` 的请求附加诊断标签，连接序号从 0 起。纯读、混跑与独立 INSERT 各做两对，交换普通与诊断顺序。630,265 次请求和 79,666 次成功提交均通过回读，无错误或未知结果。诊断侧预期的 38,176 个标签全部关联，无丢失片段。尾部样本分母先按全部客户端请求排序取得，分子是其中能做阶段归因的请求数。跨请求重合只覆盖同样被抽中的持有者。

| 场景 | 轮次 | 操作 | 普通 / 诊断操作数每秒 | 普通 / 诊断 P99 ms | 诊断尾样本 | 等待阶段占最慢 1% 的比例 |
|---|---:|---|---:|---:|---:|---:|
| 纯读 | 1 | read | 11154 / 12266 | 8.341 / 7.485 | 134 / 982 | 0.0% |
| 纯读 | 2 | read | 11056 / 15828 | 13.909 / 5.844 | 152 / 1267 | 0.1% |
| 混跑 | 1 | read | 2161 / 670 | 22.559 / 39.753 | 18 / 162 | 94.7% |
| 混跑 | 2 | read | 1905 / 1428 | 25.811 / 27.693 | 35 / 344 | 95.9% |
| 混跑 | 1 | update | 720 / 229 | 158.007 / 683.847 | 9 / 56 | 37.9% |
| 混跑 | 2 | update | 638 / 478 | 186.076 / 343.159 | 12 / 115 | 39.8% |
| 独立 INSERT | 1 | insert | 224 / 156 | 2863.562 / 2461.217 | 6 / 38 | 98.2% |
| 独立 INSERT | 2 | insert | 447 / 386 | 482.732 / 601.223 | 10 / 95 | 87.6% |

32 连接纯读两对诊断吞吐分别为普通的 110.0% 和 143.2%。这种波动与全量诊断首对下降方向相反，单独的配对差值无法测准采集开销。低采样混跑的诊断吞吐仍较普通低 24.9%–69.0%，独立 INSERT 低 13.6%–30.4%。低采样首对普通 INSERT 自身 P99 已达 2.864 s。两个 INSERT 尾组各有 6 和 10 个关联请求，辅助锁占 98.2% 和 87.6%。两个混跑读尾组分别关联 18 和 35 个请求，读门占 94.7% 和 95.9%。阶段方向与全量版一致，低采样写尾组样本有限，不能从这几对范围估计真实 P99 或优化收益。纯读还是以网关和客户端余量为主。

## 物理 WAL 短对照

普通版按每连接 8 笔固定工作量做有无 strace 对照。只统计测量窗口内指向 `mors.rocks/*.log` 的 `fdatasync` 和 `fsync`，四个追踪轮均无同步 syscall 错误。用驱动和追踪的同一 VM 实时时钟关联。表中的 P50/P99 是 syscall 本身的耗时。

| 操作 | 连接 | 成功提交 | WAL 同步调用数 | 同步 P50 / P99 ms | 追踪 / 普通整轮时间 |
|---|---:|---:|---:|---:|---:|
| UPDATE | 1 | 8 | 16 | 0.239 / 5.235 | 1.66× |
| INSERT | 1 | 8 | 24 | 5.906 / 13.665 | 4.86× |
| UPDATE | 8 | 64 | 119 | 0.339 / 4.992 | 2.00× |
| INSERT | 8 | 64 | 179 | 0.333 / 5.517 | 1.23× |

单连接重现 B-05 的 2 次同步/UPDATE 和 3 次同步/INSERT。WAL 追加记录中每条 UPDATE 有一次事务 ID 高水位写入，每条 INSERT 有一次行 ID 加一次事务 ID 高水位写入。8 连接的单轮记录仍分别有 64 和 128 次高水位写入，物理同步数已低于简单的 128 和 192 次相加。有无追踪的并发 WAL 记录均出现高水位和其他写在同一个物理批次。两次 8 连接追踪各有同步区间与最多十条请求窗口相交，跨过了部分连接的前后请求。批次证明发生合并，时窗只指示可能相关请求。追加副本也可能覆盖后台活动和取样边界间的 WAL 批次。

单连接 INSERT 追踪轮的物理耗时最不稳定，固定工作量成对结果同时含设备波动和追踪开销。所有追踪仅用来核对同步次数和批次。主矩阵的辅助同步与 native 提交百分比以 RocksDB 调用的完整耗时计，其中包括 RocksDB 内部等待、批处理和设备调用。

## 可借鉴的边界

固定 MatrixOne 以 `upstream/matrixone.toml` 中的 `f964de9bf3494da9afed7e001f0b44ba23b6f8eb` 为准。事务指标分开 CN 响应、CN 等 logtail、总体提交耗时及锁等待。操作器 `Commit` 经 `doWrite` 请求提交，`unlock` 先记 CN 响应，再在 RC 等 `CommitTS` 对应的已应用 logtail，随后解锁。等待失败在这条路径记录日志。更新快照也经 timestamp waiter，从已通知的应用水位取得下一时间戳，通知来自 logtail 各通道已应用时间的最小值。本轮引用源码行为和 B-05 双会话证据。可复用的设计是将提交确认、应用等待和锁阶段分开统计，并使读点服从已应用边界。 [指标](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/util/metric/v2/txn.go#L145-L176) · [锁指标](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/util/metric/v2/txn.go#L232-L256) · [提交流程](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L1446-L1488) · [更新快照](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/operator.go#L720-L746) · [时间戳等待器](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/txn/client/timestamp_waiter.go#L62-L90) · [logtail 通知](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/vm/engine/disttae/logtail_consumer.go#L1534-L1564)

固定 DuckDB `c3bea7d613bd28a9ef7408b12d55e2134ba2e83a` 在事务锁内分配事务起始时间和事务 ID，以已持久前沿收紧数据可见性，并用同一边界保存的上一目录版本收紧目录可见性。事务 ID 保留事务自读。WAL 同步前，发布的提交留在活跃表并记录同步偏移；同步成功后推进可见前沿再确认，已发布而同步失败则使数据库失效。mors 的 RocksDB 物理快照同时承载列存水位和目录根。如果未来引入已确认读位点，绑定 RocksDB 快照、数据和目录版本、MOBJ 引用及回收保护应是同一个可确认的发布动作，未知提交仍要封锁。只记录一个逻辑序号无法给现行物理快照补齐这些约束。 [开始事务](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L83-L110) · [持久前沿](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L362-L380) · [WAL 同步与失败](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/transaction/duck_transaction_manager.cpp#L575-L616) · [mors 读视图](../../crates/kernel/src/storage/column_engine/mvcc.rs)

[ADR 0184](../adr/0184-distributed-readiness-prerequisites.md) 的原型已撤下。当前列存以原有的 watermark 和事务结果记录发布，业务批次在 native 同步完成之后才成功返回。ID 高水位独立同步，在业务回滚后仍保留。未知 native 结果由读门 guard 在开门前封锁可见性，engine 后续停止。任何后续实现都须独立验收原生同步提交、跨回滚和重启的 ID 不重用、事务自读、目录与数据同版本、已确认提交重启可见和未知提交封锁。 [ID 预留契约](../../crates/kernel/src/object_ids.rs) · [可见性与失败](../../crates/kernel/src/rocks/visibility.rs) · [架构](../architecture.md#数据如何写入和读回)

## 后续实现与验收

维持现状能延续已经验证的正确性，也能避免用不稳定的尾部分位作为实施依据。独立 INSERT 的辅助锁归因跨全量和低采样轮重复，且 WAL 确认存在两次独立的 ID 高水位推进，具备可检验的减写机制。写门排队对照已有预期顺序，热点主要等逻辑行锁。独立与混跑 UPDATE 的提交锁等待确实可见，持有期主要与同步 native 提交重合，仅缩短发布准备的覆盖较小。改动同步提交边界将扩大正确性验证范围。已确认读位点能直接面向混跑读，但需要绑定已确认物理快照、目录、列存水位和回收保护。已撤下的原型可提供验收条件。


下一轮只试 **对行 ID 和事务 ID 复用已持久化的预留号段**。由 `object_ids.rs` 的分配入口操作数据库实例持有的可发放段，复用 `column_reserve_ids_up_to` 的持久上界推进机制。以 32 连接独立 INSERT 的辅助锁等待及 ID 同步频率为首要目标，并检查独立 UPDATE 和混跑读写。单行申请从内存分配号段内的未使用 ID，耗尽才在 `column_aux` 下推进原高水位并同步。批量调用必须和这个分配器共享不重叠的分配规则。现有批量导入已用 `IdWindow` 复用行及块 ID 的持久号段，可参考它的范围检查和连续分配。段长、单次大请求与余段的处理、两类补段是否共用一把锁是实现评审事项。核对并发发号及批量路径是否依赖全局发放顺序，尤其是将对象 ID 当作游标的读取。收益仍待同等耐久性前后对照。 [预留范围 API](../../crates/kernel/src/object_ids.rs) · [持久计数器](../../crates/kernel/src/rocks/column_space.rs) · [批量导入号段](../../crates/kernel/src/storage/column_engine/bulk_load.rs)

号段只有同步确认后才能发放。业务回滚、保存点回滚、崩溃与重开都不能重用已发放的 ID。崩溃可丢弃未发放的余段。接近上界时检查整段不能溢出，必要时退至实际请求所需长度，耗尽返回资源错误。自治同步失败时沿现有未知语义封锁身份分配，重开以磁盘上界恢复。若变更目录格式、公开行为、事务规则或持久化边界，先把这些决策及失败顺序记入 ADR。当前候选可在原高水位键与编码下验证。 [提交出口和自主预留](../adr/0184-distributed-readiness-prerequisites.md#2-即日生效的约束)

- 同初始库、同步配置、CPU、卷、RC 和驱动，重复交替 AB/BA，先量同版 A/A，重点看 32 连接 INSERT 的每提交 ID 同步次数、辅助锁等待、吞吐和每轮 P99。增加低采样对照，在同请求上核对阶段转移。独立 UPDATE、混跑分读写和热点 UPDATE 一并检查提交锁或读门的等待有无转移、每连接进展和失败率。等待改善应跨轮重复并超过同版波动。
- 验证单行、批量和并发申请无重复，边界处的段间切换、保存点回滚、业务回滚、补段同步失败及重开后只发放高水位之后的 ID。补段同步前后强杀，分别检查业务未确认和已确认提交的读回。业务批次继续同步提交，原生结果未知继续封锁并由重开后核对。
- 复验事务自读、目录和数据来自同一快照、已确认提交重启后可见，保留读门封锁及锁超时对照。将同步调用耗时与物理 WAL 同步次数分别报告，并核对容量、档位、线程和宿主 I/O 口径。 [失败测试](../../crates/kernel/src/engine/column_txn_tests.rs) · [读门测试](../../crates/kernel/src/rocks/visibility.rs)

## 复现与门禁证据

以下命令在保留的 `.claude/worktrees/b06-commit-latency-diagnosis` 根目录执行。所有夹具、冻结产物、原始记录及复算脚本在 `target/b06/`。本轮使用 `colima-a04-b05`，4 vCPU 和 14 GiB，工作树挂载可写，主仓 `.git` 挂载只读。复跑使用新标签，性能套件串行执行。

```bash
export PATH="/opt/homebrew/opt/python@3.14/libexec/bin:$PATH"
export B06_CONTEXT=colima-a04-b05
export B06_RUNTIME_IMAGE=mors-check:a04-b05-release
lab="$PWD/target/b06"
shasum -a 256 -c "$lab/frozen.sha256"
bash "$lab/run-suite.sh" review-smoke smoke
bash "$lab/run-suite.sh" review-matrix matrix
bash "$lab/run-suite.sh" review-wal wal
bash "$lab/run-sparse.sh" review-sparse
for run in review-smoke review-matrix review-wal review-sparse; do
    python3 "$lab/summarize.py" "$lab/$run"
done
python3 "$lab/report-tables.py" "$lab/review-matrix"
python3 "$lab/report-tables.py" "$lab/review-sparse"
python3 "$lab/wal.py" "$lab/review-wal"
for run in review-matrix review-sparse; do
    python3 "$lab/report-groups.py" "$lab/$run"
    python3 "$lab/report-digest.py" "$lab/$run"
    python3 "$lab/report-io.py" "$lab/$run"
done
```

重建普通版与诊断版使用同一基线和 `build.sh`。以下只改变重建产物的输出目录，冻结文件仍可用于复测。应用诊断 diff 后以逆补丁恢复源码。

```bash
bash "$lab/build.sh" ordinary rebuilt-ordinary
(
    set -e
    git apply --check "$lab/probes.patch"
    git apply "$lab/probes.patch"
    trap 'git apply -R "$lab/probes.patch"' EXIT
    bash "$lab/build.sh" diagnostic rebuilt-diagnostic
)
GOOS=linux GOARCH=arm64 CGO_ENABLED=0 go build -trimpath -o "$lab/client-rebuilt" \
    "$lab/client.go" "$lab/wire.go" "$lab/queue.go"
```

工作树的 `smoke-fixed/`、`matrix/`、`wal/`、`sparse-matrix/` 是本轮结果。Docker 内部网络与合成库卷按套件命名并保留，服务容器逐轮停止。各轮 `*.json` 含逐请求耗时、连接进展、错误、SQLSTATE、回读和未知结果。诊断 `*.stages` 含原始单调时钟阶段，下钻时按轮次及 ID 找 `B06K` 和 `B06G` 记录。`rounds.tsv`、`host-io.tsv`、`cohorts.summary`、`tail-requests.jsonl`、`queue.summary` 及 `wal.summary` 可从这些记录复算。物理 WAL 的 syscall 记录来自 `wal/*-trace.server`，解析后保留绝对时间和重叠请求 ID。WAL 副本由 `wal.py` 核对前后追加、ID 类别和合并批次。每轮 `*.before` / `*.after` 和套件 `host-iostat.txt` 保存资源观测。

首轮窄测因旧 VM 挂载退出 101，`narrow-mount-failure.*` 保留该次。修复后 `bash "$lab/narrow.sh"` 退出 0，三个过滤器各命中并通过一项。初次冒烟的 INSERT 逐键校验报错来自驱动把选读键写入样本，计数及校验和已对上。修正记录键后重建驱动再测，正式轮使用 `frozen.sha256` 中的新客户端摘要。`make inventory` 退出 0，`docs/code-size-report.md` 的生成内容一致。最终文档链接、复现命令和 diff 核对见 `links.log` 与 `final-verification.log`。

原诊断提交 `94374e7bbc7a6de0fad84caeb7765e6483cd1b0a` 的完整门禁用 `bash "$lab/check.sh"` 执行 `make check-docker`。实际退出码、时间、日志、跳过项与受测内容分别见 `check-docker.exit`、`check-docker.start` / `check-docker.end`、`check-docker.log`、`check-skips.txt` 和 `check-docker.tree`。复审比较 `committed.tree`，两者均为 `2a5aa18be50010d85dfbdc22e0b2f35ffd7a88d8`。本次文档补修只重算归档并检查文档链接与差异。原完整门禁覆盖仓库常规检查，其余独立的上游回放与 RESTORE 强杀专项不在本轮范围。 [门禁手册](../development-gates.md#2-选择本次开发门禁)
