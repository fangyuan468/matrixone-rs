# 0204 多核 morsel 调度与统一资源账本

## 状态

C-08.2 多算子证据审计和最终证据收口已完成。该 ADR 约束当前向量扫描和直接冷计数路径的实现边界，并记录 Hash Join、ORDER BY、关联子查询和冷块扫描的实际并行边界。worker 内部 stop 传播、统一 worker 上限、配置绑定、固定 fixture 下的 simultaneous launch、并发取消、资源归还和 cancel-and-drain 证据、严格汇总和容器证据已完成。本次没有改写 Hash Join、排序或关联子查询的生产算法，也没有定义通用 scheduler fairness 或 FIFO 保证。

### C-08 最终证据契约

永久汇总入口为受版本控制的 `scripts/c08_multilane_summarize.py`，malformed-log 回归在 `scripts/test_c08_multilane_summarize.py`。正式运行命令如下。

```bash
python3 scripts/c08_multilane_summarize.py --root target/c08-multilane-audit
```

脚本只接受 `scenarios-{default,1,2,4}-r{1..5}.{log,exit}` 和 `fairness-{default,1,2,4}-r{1..5}.{log,exit}`。旧命名、失败首轮和 retry 证据保存在 `target/c08-multilane-audit/history/`，正式根目录出现未编号的同前缀文件会失败。每个 `C08_METRIC`、`C08_RESULT`、`C08_RESOURCE`、`C08_WORKER_ASSERT`、取消、预算、边界、排序失败、fault 和 fairness query 记录都做完整字段解析。脚本校验请求配置、host available、effective worker、rows、结果哈希、列定义哈希、schema 哈希、错误码、时间顺序、Budget、spill、root 状态和 fairness summary 绑定。

fairness 日志名称保持兼容，测试实际核对固定 fixture 下的 simultaneous launch、并发取消、资源归还和 cancel-and-drain。所有查询在同一个 launch barrier 后直接调用 `session.execute`，不赋予 index 0 启动优先级。Session 入口的 test-only thread-local hook 使用共享原子计数分配 `launch_seq` 并记录 `launch_ns`，SortRun gate 第一次进入时使用另一组共享原子计数分配 `entered_seq` 并记录 `entered_ns`。summary 的 launch order 和 entered order 分别由 query 的序号排序得到，index 0 的 entered、cancelled、finished 时间必须与同一 query 记录精确相等。非零 index 先进入时立即释放其 SortRun 闸门，收到 index 0 的 entered 信号后才取消 index 0 并释放其闸门。每个非零 index 仍需单独发送 entered 信号并完成 20,000 行。deadline 由同一固定 fixture 的单查询实测耗时、`concurrency+2` 的调度余量、producer permit 加 effective worker width 的 permit 因子和最多 `concurrency` 个串行竞争轮次推导，并设置 2 秒最小值。这覆盖有效 worker 为 1 时前序查询依次排空 permit 的情况，同时保持有界等待。超时会取消全部 session、释放未消费的 gate、join 所有线程并 panic，线程 Drop 清理 test-only hook、Budget、spill root 和 sort 状态。

本轮的生产并行边界保持为输入扫描可以命中 lane，Hash Join build/probe/runtime filter/result merge/spill、ORDER BY 排序主体和关联子查询仍由 producer 串行执行。新增同步只存在 C-08 测试代码，未引入常驻 scheduler、work stealing、Go process 或 metrics framework。没有同输入修前修后基线，因此证据只支持正确性、资源归还和测试稳定性结论。

## 背景

`execute/scheduler.rs::CpuPool::shared()` 已经通过 `available_parallelism()` 和 `MORS_PARALLEL_WORKERS` 形成共享 CPU permit 上限，未设置环境变量时默认值为 2。`storage.rs::parallel_workers()` 过去在未设置环境变量时直接使用 `available_parallelism()`，因此直接 COUNT 与测试专用直接聚合会以另一套默认值创建 scoped worker 线程，再在 worker 执行时申请共享 permit。高核机器上这会形成多于共享 permit 上限的阻塞线程，并让预算和等待统计失去同一上限口径。

## 决定

`execute/scheduler.rs::effective_worker_limit()` 是有效 worker 上限的唯一配置来源。它使用主机可用并行度和 `MORS_PARALLEL_WORKERS`，未设置、负数文本或非数字文本回退到默认 2，`0` 归一为 1，正数受主机可用并行度限制。`CpuPool::shared()` 在 `OnceLock` 初始化时使用该函数。`storage.rs::parallel_workers()` 读取已初始化 `CpuPool` 的 `limit()`，再叠加现有的测试限制和最低 worker 数判断。这样 scheduler permit、普通冷块扫描、直接 COUNT 和测试专用直接聚合只使用同一个有效上限。

实际调用链保持在现有职责内。SQL 路由由 `execute/route.rs` 调用 `CpuPool::run_ready()`，物理扫描在 `execute/physical.rs` 的 `Coordinator::with_worker()` 创建 scoped lane。直接 COUNT 从 `storage.rs::parallel_count_with_budget()` 进入 `column_engine/read.rs::parallel_count_cold_with_budget()`，直接聚合测试入口沿同一 `parallel_workers()` 计算 worker 数。每个存储 worker 仍先通过 `Budget::reserve()`，再调用 `CpuPool::shared().with_permit()`，spill 继续由 `execute/spill.rs` 的 `SpillReservation` 管理。

一次 scoped worker 生命周期创建 `limit - 1` 个 lane。每个 lane 只有一个有界输入槽和一个有界结果槽，`Worker` 按提交顺序记录 lane 并按相同顺序 drain，保证批次合并顺序。worker 只持有自己的 reader、输入和局部结果。普通冷块扫描让所有 lane 从共享的只读块游标取块，协调者处理一个块并按输出 channel 消费 worker 结果。直接聚合路径在提交下一个批次前先取得共享 CPU 许可，并从查询 `Budget` 派生并行子预算，每个 worker 在扫描前先 reservation。

`Budget` reservation 发生在 worker 扫描开始前，队列和结果的在途数量由 lane 数和固定同步 channel 容量限制。已有 `SpillReservation` 继续负责进程级 spill 上限。协调者在直接 COUNT 等待并行 worker 的阶段通过 `pause` 归还 CPU 许可，完成等待后重新取得许可。worker 执行错误、panic、结果通道断开、取消和 scoped join 错误通过共享内部停止信号让其他 lane 退出，并保留首个可见错误。stop 置位后同步调用 `CpuPool::wake`，使排队的 `acquire_with_stop` waiter 重新检查 stop，不再取得 permit 或调用 `run`。RAII 释放 CPU、Budget 和 spill reservation。

worker 创建的 `Coordinator` 持有当前 scoped worker 的可选 stop 引用。worker 在 `pause`、`pause_with`、`receive` 和结果 drain 后重新取得 permit 时都调用 `acquire_with_stop`。主协调者和嵌套普通路径继续使用无 stop 引用的 Coordinator。已发布的真实 worker 错误保存在共享错误槽中，`Coordinator::with_worker`、`Worker::submit` 和 `Worker::drain` 的通用 stopped 返回路径统一只在查询未取消时提升为该真实错误，包含成功 output 后的 permit reacquire。producer 自身产生的非 stopped 错误保持原值。查询级 cancel 仍先于 worker stop 返回。

本次修复沿用“真实错误先发布、stop 只负责唤醒和阻止后续工作、读取方选择可见错误”的生命周期。DuckDB 的 task error manager 与 cancel-and-drain 体现同样的错误集中发布和工作回收机制，MatrixOne 的 pipeline 清理路径也在并行过程结束时回收其他 process。mors 的 scoped worker、`Budget` reservation、snapshot 借用和本地 CPU permit 生命周期不同，因此只补充共享错误槽和读取方优先级判断，不引入常驻线程、work stealing 或 Go process 抽象。

`ObjectCache` 继续使用全局互斥锁。新增命中、未命中、锁等待、错误和取消计数，锁等待通过非阻塞尝试失败后计数。没有 Linux 对照数据前不改变缓存结构。

## 对照与取舍

DuckDB 的 `src/parallel/task_scheduler.cpp` 和 `src/parallel/task_executor.cpp` 采用数据库级 worker pool、队列任务和取消时的任务回收。`pipeline_executor.cpp` 与 `pipeline_schedule.cpp` 还把 pipeline 依赖、局部执行状态和阻塞任务分开处理。mors 当前保持 scoped 生命周期和存储视图借用关系，因此先采用每 lane 一个有界槽的任务队列，没有引入常驻线程或 work stealing。worker 只接收可跨线程拥有的输入，结果在协调者处按提交顺序归并。DuckDB 的取消检查和 drain 机制对应本轮的 stop 检查与资源回收，但 mors 需要额外唤醒 CPU 许可等待者，因为许可是本地共享资源。

MatrixOne 的 `pkg/vm/pipeline/pipeline.go`、`pkg/vm/process/process2.go` 和 `pkg/sql/colexec/hashjoin` 展示了 pipeline 批循环、每个 operator 的 local state 以及错误时清理并行 process 的机制。mors 复用这些机制上的职责划分，但保留 Rust `View`、`Budget`、MOBJ 读保护和 Go↔Rust ABI 边界，不复制 Go process 或其批表示。

本次统一策略借鉴 DuckDB 在 `src/parallel/task_scheduler.cpp` 中由数据库级 scheduler 维护线程数，在 `src/parallel/task_executor.cpp` 中集中处理 task error 和 cancel-and-drain，以及 `src/parallel/pipeline_executor.cpp` 和 `src/parallel/pipeline_schedule.cpp` 对 pipeline local state 与阶段依赖的拆分。MatrixOne 的 `pkg/vm/pipeline/pipeline.go` 保留批循环，`pkg/vm/process/process2.go` 提供 query 与 pipeline context 的生命周期和 child process 清理。mors 只采用共享资源上限和集中回收的机制，继续使用 Rust 的 scoped worker、`View`、`Budget`、MOBJ 读保护和现有 ABI 边界。

异常配置的可复核结果是 `available=8` 时未设置为 2，`1` 为 1，`2` 为 2，`4` 为 4，`0` 为 1，`-1` 和非数字文本为 2，超过主机并行度的配置为 8。主机可用并行度为 1 时所有配置都归一为 1。最低 worker 数判断仍由调用方保留，因此直接 COUNT 在有效上限为 1 时返回 fallback，普通向量扫描继续使用其现有串行路径。

q15 回归测试之前根据原始 `MORS_PARALLEL_WORKERS` 文本判断是否应该有 worker。这样 `MORS_PARALLEL_WORKERS=0` 虽然生产策略已经归一到有效上限 1，测试仍会错误进入并行断言。测试现在根据 `CpuPool::shared().limit()` 判断 fallback，并用同一有效上限计算直接聚合测试的期望 worker 数。原始配置值继续保留在日志中。Docker 验证的 0 配置记录了 `effective_workers=1`、`workers_used=0`，q15 退出码为 0。

## 保留限制

当前第一轮只把普通冷块扫描、直接冷计数和直接聚合测试路径接入统一 CPU 许可。复杂算子的局部状态仍由各自算子契约管理。冷计数的生产入口已经接收查询 `Budget`，旧的测试辅助入口使用独立合成预算。q15 子进程继承外部 `MORS_PARALLEL_WORKERS`，1 worker 明确走 fallback，2 和 4 worker 记录实际 `workers_used`。普通 q15 生产查询读取每次独立的 `workers_used`、Budget peak、ObjectCache 增量、CPU waiter 增量和 spill 分区/字节。峰值 RSS 仍没有在当前容器中采集，Hash Join、排序和关联子查询没有独立接入 C-08 lane 计数，结果测试不作为多核命中证据。线程创建统计只记录直接 COUNT 每轮的最大 scoped worker 数，累计多轮创建数不用于判断并发上限。没有同输入修前修后吞吐对照，不宣称性能收益。

## 验证结果

调度器窄测命令在 `mors-check:local` 中通过 25 项，覆盖 CPU limit 为 1、2、4 时的 lane 数、FIFO 等待、取消、断连、错误广播、panic、排队 waiter stop 唤醒、Coordinator 重新取 permit 的 stop 传播、后提交真实错误优先、stop 后 submit 拒绝和许可退费，并包含统一配置策略的正反例。q15 的 `q15_parallel_attempt_and_fallback` 在未设置、0、1、2、4 配置下独立进程退出码均为 0，其中 0 配置日志记录 `effective_workers=1` 和 `workers_used=0`。直接 COUNT 的 `sql_large_cold_aggregate_matches_scalar_with_overlays` 在默认、0、1、2、4 配置下独立进程退出码均为 0，0 配置记录有效上限为 1、实际活动 worker 为 0、最大 scoped worker 创建数为 0，其余配置分别记录有效上限 2、1、2、4，活动 worker 为 2、0、2、4，最大创建数为 2、0、2、4。q15 日志还记录了 Budget peak、ObjectCache 增量、CPU waiter 增量和 spill 统计。修复前 0 配置的 q15 失败日志保留在本次修补前的运行记录中，失败位置为原始配置断言。修复后完整证据位于 `target/c08-worker-cap-fix/`。`make check-docker`、Python 脚本门禁和 `make inventory` 的最终退出码在该目录记录。

## C-08.2 第一轮多算子审计

### 断言和正式证据门禁

`c08_multilane_audit_tests.rs` 现在把扫描 lane 计数作为测试契约。冷块聚合以及 ORDER BY 内存、强制 spill、LIMIT/OFFSET 和失败后重跑场景读取 `CpuPool::shared().limit()` 与当前 fixture 块数。有效上限为 1 时必须保留串行 fallback，较大上限时必须实际命中至少两个 lane，并且不能超过有效 worker 与 fixture 块数的较小值。Hash Join 内存和 spill 场景固定断言 `workers_used=0`，关联 EXISTS、IN 和标量子查询固定断言 `workers_used=0`，同时保留 `run_nested()` 的候选构建、依赖计划和 probe 计数。测试不对完整测试套件中的全局 active permit 做绝对断言。

`scripts/c08_multilane_summarize.py` 只读取 `scenarios-{default,1,2,4}-r{1..5}` 和 `fairness-{default,1,2,4}-r{1..5}` 这 40 组正式输入日志及退出码。target 下的 wrapper、verification、RSS helper 和辅助日志可以存在，但旧 scenarios/fairness 无编号文件、retry 文件和失败首轮必须在 history。缺文件、非零退出码、字段解析失败、重复结果、launch/entered order 缺失或重复、结果/列定义/schema 哈希不一致都会返回非零。脚本还校验扫描 lane、Hash Join 和关联子查询的主体边界，每个场景的 `active_permits`、Budget、spill reservation，以及 fairness 的 simultaneous launch、最终 permit、index 0 取消错误码、20,000 行结果、Budget 和目录清理。它继续输出 p50、p95、p99 和集合值。

### 实际调用链和并行边界

SQL 路由在 `execute/route.rs` 进入 `CpuPool::run_ready()`。物理计划的扫描节点通过 `execute/physical.rs` 中的 `Coordinator::with_worker()` 提交冷块 morsel。`run_ready()` 持有 producer 的 CPU permit，`with_worker()` 为其余 lane 创建 scoped 线程，每个 lane 通过 `Budget`、共享 CPU permit 和有界 channel 执行自己的扫描工作，producer 按提交顺序 drain 结果。`LAST_WORKERS_USED` 是冷块扫描和 ORDER BY 输入扫描实际使用 lane 的计数。

Hash Join 由 `physical.rs::HashJoinOp::execute` 在 producer 线程执行。build 表构建、probe、runtime filter、结果拼接以及内存路径和 spill 分区递归都没有进入 `with_worker()`。本轮普通 Hash Join 和强制 spill 的 `workers_used` 都是 0，最大活动 permit 是 1。输入表的冷块扫描可以命中 lane，但这不能作为 Hash Join 本身并行的证据。

ORDER BY 的输入扫描沿物理扫描路径进入 `with_worker()`，所以内存排序、外部排序的 run 写入和 LIMIT/OFFSET 输入都能观察到扫描 lane。排序比较、run spill、run merge、完整结果构造和 LIMIT/OFFSET 选择仍在 producer 线程。排序场景的 `workers_used` 为 2，单 worker 配置为 0，Hash Join 的排序结果核对保留重复行和 NULL。

关联子查询由 `execute/subquery.rs` 的 `run_nested()` 同步执行候选构建、依赖探测和结果合并。`run_nested()` 创建不带 worker 的 `Coordinator`，因此 EXISTS、IN 和标量子查询的 `workers_used` 都是 0，最大活动 permit 是 1。`ExecutionStats` 仍记录了候选构建、依赖计划和 probe 计数，证明执行的是现有关联子查询路径。

冷块扫描和聚合是本轮唯一同时具备实际 lane 计数和多 worker 命中的算子级外围路径。默认、2 和 4 worker 的 `cold_scan_aggregate` 分别记录 `workers_used=2`、`2` 和 `4`，1 worker 记录 0 并走串行 fallback。四类场景都在同一合成数据上运行，所有重复的结果哈希一致。数据规模是冷块表 12,000 行，build 和 probe 各 2,500 行，排序表 12,000 行，外层表 3,000 行，内层表 900 行。冷块 fixture 实际产生 8 个冷块，公平性 fixture 实际产生 2 个冷块。

`Budget` 由 `batch::lease::Budget` 沿物理计划和存储读取路径计费，worker 在读取前 reservation，查询完成后所有场景 `budget_used=0`。Hash Join spill 由 `execute/spill.rs` 的 `SpillReservation` 和 `HashPartitions` 负责，排序 spill 由 `sort.rs` 的外部 run 和同一账本负责。ObjectCache 计数来自 `storage/column_engine/object.rs`，五元组依次表示命中、未命中、锁等待、错误和取消。查询取消由 Session cancel 传播，worker stop 由 scheduler 唤醒 permit waiter。排序和 Hash Join 结果由 producer 按现有顺序语义合并。

### 五次重复的查询测量

下表的时间单位是毫秒，格式为 `p50/p95/p99`。`w` 是实际 worker lane 数，`m` 是查询期间观测到的最大活动 CPU permit。RSS 是 Linux 容器内测试进程的峰值 `VmHWM`，按配置下五个场景进程取 p50/p95/p99，单位是 KiB。它包含 fixture 建立和同一测试进程中的场景执行，不能解释为单条 SQL 的独立 RSS。

| 场景 | 配置 | 时间 | rows | w | m | RSS p50/p95/p99 |
| --- | --- | --- | ---: | ---: | ---: | ---: |
| 冷块扫描聚合 | default | 290.30/313.20/316.75 | 1 | 2 | 2 | 119404/119590/119627 |
| 冷块扫描聚合 | 1 | 290.68/302.66/304.95 | 1 | 0 | 1 | 118216/118219/118220 |
| 冷块扫描聚合 | 2 | 300.32/310.16/311.21 | 1 | 2 | 2 | 119388/119591/119630 |
| 冷块扫描聚合 | 4 | 289.41/294.83/295.68 | 1 | 4 | 3,4 | 119892/120174/120217 |
| Hash Join 内存 | default | 212.97/233.68/236.42 | 29729 | 0 | 1 | 119404/119590/119627 |
| Hash Join 内存 | 1 | 213.71/342.69/368.19 | 29729 | 0 | 1 | 118216/118219/118220 |
| Hash Join 内存 | 2 | 216.92/226.22/228.06 | 29729 | 0 | 1 | 119388/119591/119630 |
| Hash Join 内存 | 4 | 209.89/212.65/212.69 | 29729 | 0 | 1 | 119892/120174/120217 |
| Hash Join 强制 spill | default | 266.87/281.03/282.59 | 29729 | 0 | 1 | 119404/119590/119627 |
| Hash Join 强制 spill | 1 | 265.14/297.20/303.57 | 29729 | 0 | 1 | 118216/118219/118220 |
| Hash Join 强制 spill | 2 | 263.41/271.43/272.92 | 29729 | 0 | 1 | 119388/119591/119630 |
| Hash Join 强制 spill | 4 | 257.78/269.31/271.41 | 29729 | 0 | 1 | 119892/120174/120217 |
| ORDER BY 内存 | default | 36.56/43.63/44.79 | 12000 | 2 | 2 | 119404/119590/119627 |
| ORDER BY 内存 | 1 | 40.68/41.62/41.69 | 12000 | 0 | 1 | 118216/118219/118220 |
| ORDER BY 内存 | 2 | 37.90/40.36/40.67 | 12000 | 2 | 2 | 119388/119591/119630 |
| ORDER BY 内存 | 4 | 37.46/37.79/37.82 | 12000 | 2 | 3 | 119892/120174/120217 |
| ORDER BY 强制 spill | default | 56.03/68.90/71.27 | 12000 | 2 | 2 | 119404/119590/119627 |
| ORDER BY 强制 spill | 1 | 59.33/59.94/60.02 | 12000 | 0 | 1 | 118216/118219/118220 |
| ORDER BY 强制 spill | 2 | 56.33/62.74/63.71 | 12000 | 2 | 2 | 119388/119591/119630 |
| ORDER BY 强制 spill | 4 | 55.82/56.56/56.62 | 12000 | 2 | 3,4 | 119892/120174/120217 |
| ORDER BY LIMIT/OFFSET | default | 12.59/14.61/14.95 | 20 | 2 | 2 | 119404/119590/119627 |
| ORDER BY LIMIT/OFFSET | 1 | 16.18/16.41/16.44 | 20 | 0 | 1 | 118216/118219/118220 |
| ORDER BY LIMIT/OFFSET | 2 | 13.10/15.74/16.19 | 20 | 2 | 2 | 119388/119591/119630 |
| ORDER BY LIMIT/OFFSET | 4 | 12.57/13.26/13.37 | 20 | 2 | 3 | 119892/120174/120217 |
| 关联 EXISTS | default | 147.62/158.91/159.41 | 1178 | 0 | 1 | 119404/119590/119627 |
| 关联 EXISTS | 1 | 145.40/148.06/148.47 | 1178 | 0 | 1 | 118216/118219/118220 |
| 关联 EXISTS | 2 | 148.45/158.66/160.48 | 1178 | 0 | 1 | 119388/119591/119630 |
| 关联 EXISTS | 4 | 140.87/144.33/144.86 | 1178 | 0 | 1 | 119892/120174/120217 |
| 关联 IN | default | 129.00/140.09/141.11 | 1178 | 0 | 1 | 119404/119590/119627 |
| 关联 IN | 1 | 126.01/137.69/139.94 | 1178 | 0 | 1 | 118216/118219/118220 |
| 关联 IN | 2 | 131.21/135.85/135.99 | 1178 | 0 | 1 | 119388/119591/119630 |
| 关联 IN | 4 | 125.66/128.07/128.53 | 1178 | 0 | 1 | 119892/120174/120217 |
| 关联标量子查询 | default | 125.49/125.78/125.82 | 3000 | 0 | 1 | 119404/119590/119627 |
| 关联标量子查询 | 1 | 122.76/125.72/125.94 | 3000 | 0 | 1 | 118216/118219/118220 |
| 关联标量子查询 | 2 | 127.13/131.53/132.16 | 3000 | 0 | 1 | 119388/119591/119630 |
| 关联标量子查询 | 4 | 121.87/126.71/127.53 | 3000 | 0 | 1 | 119892/120174/120217 |

资源结果按配置归纳如下。每个配置都重复 5 次，表内预算是该场景五次运行中固定输入下的 `Budget peak`，最终 `Budget used` 均为 0。ObjectCache 只列命中、未命中、锁等待、错误、取消。CPU waiter 只列等待次数和累计等待纳秒。

| 场景 | 配置 | Budget peak KiB | spill 分区/字节 | runtime filter | ObjectCache | CPU waiter |
| --- | --- | ---: | ---: | ---: | --- | --- |
| 冷块扫描聚合 | default / 1 / 2 / 4 | 6978 / 3590 / 6968 / 7784 | 0 / 0 | 0 | (32,0,0,0,0) / (32,0,0,0,0) / (32,0,0,0,0) / (32,0,0,0,0) | (0,0) / (0,0) / (0,0) / (0,0) |
| Hash Join 内存 | default / 1 / 2 / 4 | 7612 / 7612 / 7612 / 7612 | 0 / 0 | 1, 60 rows pruned | (0,0,0,0,0) | (0,0) |
| Hash Join 强制 spill | default / 1 / 2 / 4 | 7620 / 7620 / 7620 / 7620 | 266 / 215604 | 1, 60 rows pruned | (0,0,0,0,0) | (0,0) |
| ORDER BY 内存 | default / 1 / 2 / 4 | 5649 / 4204 / 5649 / 5649 | 0 / 0 | 0 | (8,0,0,0,0) | (0,0) |
| ORDER BY 强制 spill | default / 1 / 2 / 4 | 5649 / 4204 / 5649 / 5649 | 21 / 564720 | 0 | (8,0,0,0,0) | (0,0) |
| ORDER BY LIMIT/OFFSET | default / 1 / 2 / 4 | 5649 / 4204 / 5649 / 5649 | 0 / 0 | 0 | (8,0,0,0,0) | (0,0) |
| 关联 EXISTS | default / 1 / 2 / 4 | 4924 / 4924 / 4924 / 4924 | 0 / 0 | 0 | (0,0,0,0,0) | (0,0) |
| 关联 IN | default / 1 / 2 / 4 | 2598 / 2598 / 2598 / 2598 | 0 / 0 | 0 | (0,0,0,0,0) | (0,0) |
| 关联标量子查询 | default / 1 / 2 / 4 | 3477 / 3477 / 3477 / 3477 | 0 / 0 | 0 | (0,0,0,0,0) | (0,0) |

Hash Join 内存和强制 spill 的结果哈希都是 `5272dc09ff2348d62b39e5d3e38e35f328ff3c6ae36f584d5adeb6d94eaa9974`。ORDER BY 内存和强制 spill 的结果哈希都是 `d977366a8c482f59ffe015ab78a7051683c25d87dcd6a103e2f06cfb12780ee4`，LIMIT/OFFSET 的哈希是 `48f0a7db457b31b2b3a2e2d8862a11242758f681461429e720cd554af40bdf21`。EXISTS 和 IN 的哈希都是 `b771f94c1fc5a4bda9e442fa46f18c78c038b3cc3f9a979307c6b948a257a0cd`，标量子查询哈希是 `26c3583e7f7a54e751cf1aa3e3aa6b50e4c2d0770e671ec81ef030200d7507c1`。每个重复的哈希集合只有一个值，说明 NULL、重复键、重复行和完整排序结果在配置间保持一致。

### 并发公平性

固定 fixture 下的并发语义测试在独立会话中 simultaneous launch 2 个和 4 个查询，每个配置重复 5 次。index 0 查询被取消并返回 1317，其余查询均返回 20,000 行。default、1、2、4 配置的有效 worker 分别为 2、1、2、4。2 并发时未观察到等待循环。4 并发时五次累计等待循环和等待纳秒范围如下，等待计数是 `Condvar` 等待循环次数，不是查询数量。

| 配置 | 4 并发 p50/p95/p99 秒 | 等待循环范围 | 等待纳秒范围 | 其他查询 |
| --- | ---: | ---: | ---: | --- |
| default | 3.67–3.80 / 3.67–3.80 / 3.67–3.80 | 289011–332775 | 7,151,387,600–7,877,026,405 | 3 个查询均 20,000 行 |
| 1 | 4.76–5.09 / 4.79–5.12 / 4.79–5.13 | 436077–442908 | 10,740,373,087–11,574,087,033 | 3 个查询均 20,000 行 |
| 2 | 3.62–3.97 / 3.62–3.97 / 3.62–3.97 | 288794–334019 | 7,086,781,362–8,157,509,796 | 3 个查询均 20,000 行 |
| 4 | 0.61–0.65 / 0.62–0.65 / 0.62–0.65 | 0–513 | 0–31,572,504 | 3 个查询均 20,000 行 |

所有固定 fixture 运行结束后 `active_permits=0`。场景查询和重执行都断言 `Budget.used()==0`，Hash Join、排序、取消重执行和并发语义线程均没有发现 permit 或 spill 资源泄漏。2 并发和 4 并发都证明取消 index 0 后其他会话可以完成，但本轮没有建立跨负载公平阈值或 FIFO 保证，结论限于这组固定输入和 5 次重复。

### 参考实现取舍和下一刀

本轮继续采用 DuckDB `src/parallel/task_scheduler.cpp`、`task_executor.cpp`、`pipeline_executor.cpp` 和 `pipeline_schedule.cpp` 中的数据库级任务上限、集中错误处理、cancel-and-drain 和 pipeline 阶段依赖思想。没有引入 DuckDB 的常驻 scheduler、work stealing 或 operator local state，因为 mors 当前的 scoped worker、`View` 借用和查询 `Budget` 生命周期要求在 coordinator 返回前完成 lane drain。

本轮参考 MatrixOne `pkg/vm/pipeline/pipeline.go`、`pkg/vm/process/process2.go`、`pkg/sql/colexec/hashjoin`、`pkg/container/batch` 和 `pkg/container/vector` 对批循环、process local state、operator local state 和错误清理的职责划分。没有复制 Go process 或 MO 批类型，仍使用 Rust `View`、`Budget`、MOBJ 读保护和既有 Go 到 Rust ABI 边界。

下一轮只选择 Hash Join。证据表明它的 build、probe、runtime filter、结果合并和 spill 分区执行都在 producer 线程，内存和 spill 两条路径的 `workers_used` 都是 0，而冷块输入扫描已经具备 lane。最小设计范围是把 build partition、probe partition 或独立 spill partition 作为可拥有的 morsel，给每个 worker 分配 operator local hash state，按 partition 顺序由 producer 合并结果。实现前必须明确 build/probe state 的所有权、重复键和 NULL 语义、runtime filter 发布点、输出顺序约束、`Budget` 和 `SpillReservation` 计费点、cancel-and-drain 错误传播以及 spill 递归的最大并行深度。排序和关联子查询暂不与 Hash Join 同轮改动。

### 未完成项和证据限制

- 本轮没有同一输入上的修前修后基线，因此不能宣称性能收益。worker=1、2、4 的差异只描述当前实现的观测值。
- RSS 由 Linux 容器内 `target/c08-multilane-audit/rss_sample.py` 对已编译测试进程采样并读取 `VmHWM`。它是测试进程峰值，包含 fixture 建立，不是单条 SQL 的峰值 RSS。
- Hash Join、排序和关联子查询本身没有新增生产 lane。`workers_used=0` 是实际运行计数和 `max_active_permits=1` 的证据，输入扫描仍可能独立命中 lane。
- C-08 fixture 现在通过实际 SQL 入口覆盖 ORDER BY run 写入后的取消、spill 预算失败、专用临时目录清理和失败后的重跑。现有 `sort.rs` spill 失败预算测试继续作为外部排序清理的窄测补充。
- 公平性只使用固定的 20,000 行合成表、2 个冷块和 2/4 并发，各配置 5 次。没有据此定义跨负载的公平性阈值。
- 证据、汇总脚本和真实退出码位于 `target/c08-multilane-audit/`。本节的数字来自重采集后的 `repair-summary.tsv`，早期探测日志没有纳入汇总。

### C-08.2 证据补全

2026-12-21 在 `c08-multilane-audit` 工作树补齐了 C-08.2 的执行中取消、预算失败、临时目录清理和完整结果证据。生产代码只增加了 `#[cfg(test)]` 的 Hash Join build、排序 run 和 spill 根目录测试闸门，没有实施 Hash Join、ORDER BY 或关联子查询的生产并行化。

最终修正版窄测在 `mors-check:local` 中退出码为 0。`repair-c08-narrow-r5.exit` 记录两个 C-08 测试通过，`repair-scheduler-narrow.exit`、`repair-sort-narrow.exit`、`repair-spill-narrow.exit`、`repair-subquery-narrow.exit` 和 `repair-related-tests.exit` 均为 0。default、1、2、4 worker 的场景和公平性证据各重复 5 次，40 个测试进程的退出码均为 0，严格汇总脚本 `repair-summary.exit` 为 0。

Hash Join 的内存路径和强制 spill 路径都由 producer 执行 build、probe、runtime filter、结果合并和 spill 分区递归。输入扫描可以命中 lane，但不代表 Hash Join 主体并行。最终窄测中 Hash Join 取消闸门的 `entered_ns=16842167`、`cancelled_ns=16862375`、`finished_ns=16898500`，返回错误码 1317。清除 cancel 后同一 Session 重跑 29,729 行，结果哈希为 `5272dc09ff2348d62b39e5d3e38e35f328ff3c6ae36f584d5adeb6d94eaa9974`，列定义哈希为 `772fec1b0523f09fb19f75c7c94c9606d8fce70c7aa82fea3e8b565aaadfef49`，schema 哈希为 `34962a5bb52612395b99b64603e37ce463074a86a3f7c2a7034a38f0c2fccb66`。取消结束时 Budget、spill 计数和专用 spill 目录均已归还或为空。

ORDER BY 的输入扫描可以命中 lane，排序比较、run 写入、run merge、结果构造和 LIMIT/OFFSET 选择仍在 producer 线程。强制外部排序产生 21 个 spill 分区和 564720 字节，内存与 spill 结果哈希均为 `d977366a8c482f59ffe015ab78a7051683c25d87dcd6a103e2f06cfb12780ee4`。取消闸门的 `entered_ns=7584500`、`cancelled_ns=7601250`、`finished_ns=7730125`，返回错误码 1317，重跑返回 12,000 行并保留相同列定义和 schema 哈希。SQL 入口受控 spill 预算失败返回 1037，`budget_used=0`、`spill_used_after=0`、专用目录为空，失败后同一 Session 重跑结果恢复一致。LIMIT/OFFSET 返回 20 行并与完整排序结果切片一致。

关联 EXISTS、IN 和标量子查询都通过 `run_nested()` 同步完成候选构建、依赖探测和 probe，`workers_used=0`。每类查询都保存完整 Reply、列定义哈希和 schema 哈希，并用独立 JOIN/GROUP BY 基线比较行值和字段类型。EXISTS 与 IN 各返回 1,178 行，哈希为 `b771f94c1fc5a4bda9e442fa46f18c78c038b3cc3f9a979307c6b948a257a0cd`。标量子查询返回 3,000 行，哈希为 `26c3583e7f7a54e751cf1aa3e3aa6b50e4c2d0770e671ec81ef030200d7507c1`，结果包含无匹配键的 NULL。候选路径进入后父 Budget 失败返回 1037，释放后父 Budget 和 spill 账本归零。执行中取消的代表性时序为 EXISTS `entered_ns=2543375`、`cancelled_ns=2559667`、`finished_ns=2646209`，IN `2318500/2338333/2417791`，标量 `2378916/2393750/2465708`，三者均返回 1317，重跑结果和元数据恢复一致。

并发语义测试在每个独立 Session 中持有独立 Budget、spill 根目录和 ExecutionStats。所有 session 在同一个 launch barrier 后真实调用 `session.execute`，test-only hook 分配 launch 序号，gate 分配 entered 序号，日志保存两类序号及各自的相对时间。summary 的两类 order 和 index 0 的三个时间字段与 query 明细逐条绑定。index 0 收到生产路径 entered 信号后才取消，其他查询可以先 entered，且在 2 和 4 并发下均完成 20,000 行。每条 `C08_FAIR_QUERY` 都记录 launch、entered、cancelled、finished、Budget peak/used、spill 分区/字节、CPU waiter 次数/时间和目录清理状态。结论只适用于固定合成数据、default/1/2/4 worker、2/4 并发和每组 5 次重复。本轮没有定义跨负载公平阈值，因此文档使用“simultaneous launch、并发取消、资源归还和 cancel-and-drain”，不把 waiter 观察值解释成通用 scheduler fairness 或 FIFO 保证。

RSS 是 Linux 容器内测试进程的 `VmHWM` 峰值，包含 fixture 建立和同一进程内的全部场景，属于进程级观测，不是 SQL 级 RSS。汇总脚本对时间输出 p50/p95/p99，对 Budget、spill、ObjectCache、CPU waiter 和最终 used 输出 p50/p95/p99、固定值或集合。五次结果哈希、列定义哈希和 schema 哈希出现多个值时脚本返回非零。没有修前修后同一输入、同一环境的对照基线，因此本轮不宣称性能收益，也不据 wall time 或 RSS 观测推导性能退化。

下一刀仍只选择 Hash Join。它已经有冷块输入 lane，串行边界集中在 build、probe、runtime filter、结果合并和 spill。实施前需设计可拥有的 build/probe 或 spill partition morsel、每 worker 的 operator-local hash state、重复键和 NULL 的语义保持、runtime filter 发布点、结果顺序约束、Budget 与 SpillReservation 计费、cancel-and-drain、错误优先级以及 spill 递归最大并行深度。ORDER BY 和关联子查询继续保留现有 producer 串行边界，等待独立设计和证据。

## C-08.2 证据配置绑定与独立 fixture 修复

本轮修复 C-08.2 证据门禁的两个缺口。汇总脚本把正式文件名 `default`、`1`、`2`、`4` 绑定到日志中的 `requested_workers=unset`、`1`、`2`、`4`。场景 fixture、每条 metric、worker assertion 和 fairness 记录都带有请求值、host `available_workers` 和 effective worker。汇总脚本按 `max(1, min(available_workers, requested_limit))` 重算 effective，其中 default 的请求上限为 2，显式配置的上限分别为 1、2、4。内部字段互相相等不足以通过，文件改名或字段篡改会返回非零。

`audit_sort` 现在使用独立的主键列存 fixture，并在数据写入后单独调用 `seal_blocks()`。`C08_FIXTURE` 同时记录 `cold_blocks` 和 `sort_blocks`。冷块聚合的 worker assertion 只能使用 `cold_blocks`，`order_by_memory`、`order_by_forced_spill`、`order_by_limit_offset` 和 `order_by_after_failure` 只能使用 `sort_blocks`。两类 fixture 都要求至少两个 block，避免用另一张表的碰巧相同数量证明 ORDER BY 输入扫描。

本次正式证据运行在 host `available_workers=4` 上。default 的 requested 为 `unset`、effective 为 2，配置 1 的 requested 为 1、effective 为 1，配置 2 的 requested 为 2、effective 为 2，配置 4 的 requested 为 4、effective 为 4。每组场景日志的 `cold_blocks=8`、`sort_blocks=8`，公平性 fixture 为 2 blocks。窄测、40 个正式进程和严格汇总均以真实退出码记录在 `target/c08-multilane-audit/`。

Hash Join 的 build、probe、runtime filter、结果合并和 spill 仍在 producer 线程。ORDER BY 的排序比较、run 写入、run merge 和结果选择仍在 producer 线程，只有输入扫描可以命中 lane。关联 EXISTS、IN 和标量子查询仍通过 `run_nested()` 同步完成，`workers_used=0`。本轮没有实现上述三类生产路径的并行化，也没有同输入修前修后基线，因此不宣称性能收益。

## C-08.2a 固定输入 Release 基线（2026-12-24）

### 观测选择

- DuckDB `c3bea7d6` 的 `src/parallel/task_scheduler.cpp`、`task_executor.cpp` 把任务投递、错误汇集、CancelAndDrain 分开。`pipeline_schedule.cpp` 构造阶段依赖，`pipeline_executor.cpp` 获取 source/sink 局部状态。这里分别核对扫描 lane、调用线程 CPU 和错误后的资源归还，不引入常驻调度器或任务窃取。
- MatrixOne `f964de9b` 的 `pkg/vm/pipeline/pipeline.go`、`pkg/vm/process/process2.go` 分离运行与取消上下文，`pkg/sql/colexec/hashjoin/{join,spill}.go` 分开 probe、finalize 与溢写读取，`pkg/container/batch`、`pkg/container/vector` 负责批次与向量释放。本次沿用 Rust 的 Budget、permit、spill 和 ObjectCache 计数，不复制 Go process 或引入新指标框架。
- `crates/kernel/src/c08_multilane_audit_tests.rs` 仅在测试中编译。Linux getrusage 的 SELF 给出全进程 user/sys，THREAD 给出调用 Session::execute 的 producer CPU（含解析、执行和结果收集）。墙钟只包围 execute。两次 CPU 采样还含计时调用开销。ru_maxrss 是到 SQL 返回时的进程高水位，含启动和开库。独立进程消除 OnceLock 和进程内缓存继承，文件系统页缓存没有清空。
- S-01a 后按 `execute/physical/` 目录核对。`scan.rs` 按实际取块记录 lane，含协调者，单路 fallback 计 0。`hash_join.rs` 的 build 入口、`sort.rs` 的写 run 回调和 `execute/subquery.rs` 的候选读取回调校验当前线程。Hash Join 的 probe、过滤器发布、分区与结果合并沿同步调用链运行。排序比较、写 run、merge_into 与结果选择也在 producer，分页走 TopN。子查询 `execute/scheduler.rs::run_nested` 同步调用闭包。除回调和算子统计外，这些阶段归属由源码确认，没有逐阶段独立耗时。Join 带 ORDER BY，不能把整条 SQL 的 CPU 都归给哈希表。

### 复现与输入

基线 `31e3acc871f3aa19f34531929383b034f504f134` 加本次测试。Apple M5（10 CPU、32 GiB），独立 Colima Linux aarch64（8 vCPU、12 GiB），在线数和 nproc 均 8，cpu.max 为 `max 100000`，memory.max 为 max。四档复用同一 mors-check:local 镜像 `4a83c0d0662e`、Rust 1.97.1 和测试二进制 `b9b2395dae6fa7ec70a0570328ec0a5b090d4302c6feda89d2c71a0d5193c675`。在空构建目录、已备好锁定依赖的 Linux 容器内执行：

~~~sh
export CARGO_TARGET_DIR=/cargo-target RUSTFLAGS="-C link-arg=-fuse-ld=lld"
cargo test --offline --locked --release -p mors-kernel --lib --no-run
python3 scripts/c08_release.py target/c08-2a-release-baseline/measured /cargo-target/release/deps/mors_kernel-????????????????
~~~

整数序列从 1 起按固定模数生成，无随机种子。只建一次库，关闭后台维护。冷表 100,000 行，24 次每次最多 4,000 行 seal，保留热尾。Join 两侧 24,000 和 32,000 行，含 NULL 和重复键。排序按 k、v，保留重复行，分页取偏移 30 后 20 行。关联外表 6,000 行、内表 900 行，含重复外行、NULL 和未匹配键。每次先复制关闭的合成库，再启动全新进程。固定每轮场景顺序，轮换 worker 起点。预热编号 0、1 不计入统计，2–11 的分位数按 (n−1)p 线性插值。目录中每项有 stdout、stderr、exit、JSON。独立汇总用 `python3 scripts/c08_release.py target/c08-2a-release-baseline/measured`。

建库进程共 21.67 s，其中冷表写入 13.62 s、seal 259 ms。单次查询明显短于从零写库，不能用生成到返回的总时长衡量扫描。各样本的复制、进程启动和开库均在计时外。开库可预热缓存，冷块指存储布局，不代表冷页缓存。

### 四档结果与决策

9 个场景各档 10 个有效样本，共 360 次，另 72 次预热。下表为墙钟 p50（ms），末列是 8 档 producer CPU p50（ms）。输入构造仅做一次，40 次有效聚合扫描共 23.885 s，超过冷表写入与 seal 合计。单次扫描未超过建库成本。有效样本进程启动 2.05–7.08 ms，开库 32.59–151.98 ms。

| 场景 | 1 | 2 | 4 | 8 | producer 8 |
|---|---:|---:|---:|---:|---:|
| 扫描聚合 |605.971|598.718|592.139|598.734|597.768|
| Join 内存 |300.046|274.198|269.151|270.997|270.800|
| Join spill |310.680|281.166|285.333|290.150|284.389|
| 排序内存 |604.064|605.824|603.206|605.357|604.403|
| 排序 spill |611.880|608.476|610.149|615.512|600.252|
| 分页 |558.348|560.224|554.689|559.026|557.910|
| EXISTS |55.301|56.054|56.660|54.363|54.260|
| IN |50.462|52.031|49.786|51.661|51.565|
| 标量 |51.931|51.683|53.599|51.835|51.736|

主机始终可见 8，requested 与 effective 逐条相等。下表为各档 90 次有效查询的极值与合计。permit 列仅指扫描类场景，Join 与关联场景均为 0 条扫描 lane、峰值 1 permit。

| effective | 扫描 lane | 活跃 permit 峰值范围 | Budget 最大 B | RSS 最大 KiB | 缓存命中 / 锁等待 |
|---:|---:|---:|---:|---:|---:|
|1|0|1|27898928|79436|3840 / 0|
|2|2|2|27897904|79676|3840 / 12|
|4|4|3–4|27897392|79628|3840 / 25|
|8|7–8|3–4|27897392|79976|3840 / 26|

- 8 档仅外排出现 7 条实际 lane。取块计数与同时持有许可数不同。各档 CPU 等待次数和时间、缓存 miss/错误/取消均为 0。逐样本 Budget、活跃许可、spill 余额归零，专用 spill 目录为空。独立窄测覆盖取消 1317、资源失败 1037 与重跑。
- Join 返回 45,566 行，每次一次 build、一个运行时过滤器、剪掉 8,584 行。强制 spill 为 64 分区、1,168,432 B。排序返回 100,000 行，外排 42 次阈值写回调，加末批共 43 个 run、4,715,792 B。两组内存与磁盘结果逐组同序同哈希，分页等于完整结果切片。三类关联每次候选读取 900、构建 1、依赖计划 1、probe 6,000。四档所有场景完整结果、列定义和 schema 各自一致。
- 同输入同构建可比较配置差异。扫描 4 档 p50 低 2.3%，8 档只低 1.2%。Join 内存 4 档低 10.3%，但没有扫描 lane，不能归因于主体并行。内存排序、外排和分页的 8/1 墙钟比分别为 1.002、1.006、1.001。各场景每次 producer CPU 至少占墙钟的 96%，进程 CPU 还含其他线程。
- **下一步暂不改生产算子。** 外排中位数最长，但扫描聚合与内存排序也接近 600 ms，三者的投影和结果物化量不同，不能相减认定排序成本。优先给同投影、同输出规模的无排序对照加上输入、比较、写 run、归并和结果收集分段计时，再决定是否先做 ORDER BY。没有实现前后对照、跨负载竞争或长尾容量实验，不推断通用加速、公平性或 FIFO。

## C-08.2b 同投影排序归因（2026-12-24）

### 对照和阶段边界

从本地 `25d6d27b884c1e8f9cc03c6568fbf6011972c714` 接续。复用 C-08.2a 的生成规则、100,000 行 cold_t、进程隔离和轮换顺序。每次从同一个已关闭的合成库复制。以下 SQL 均无过滤条件，读取 k 和 v，保留 NULL 和重复行。

| 测量标签 | SQL | 输出 |
|---|---|---:|
| sort_control | `SELECT k,v FROM cold_t` | 100,000 |
| sort（内存） | `SELECT k,v FROM cold_t ORDER BY k,v` | 100,000 |
| sort_disk | 同 sort，测试侧阈值 256 KiB | 100,000 |
| page（Top-N） | `SELECT k,v FROM cold_t ORDER BY k,v LIMIT 20 OFFSET 30` | 20 |

DuckDB `c3bea7d6` 的 `src/execution/operator/order/physical_order.cpp` 分开 sink 局部状态、finalize 和 source。MatrixOne `f964de9b` 的 `pkg/sql/colexec/order/order.go` 与 `mergeorder/{order,spill}.go` 分开排序、选取和溢写输出。这里只借鉴边界。保持 mors 的同步回调、共享预算和既有错误传播，未引入新执行路径。

`Session::execute` 经 `engine/session_execute.rs`、`execute/route.rs` 进入 `PhysicalPlan::run`。Linux 测试用线程局部计时，进入子回调暂停父阶段，退出后恢复；异常退出由 Drop 清理。墙钟取 Instant，调用线程 CPU 取 CLOCK_THREAD_CPUTIME_ID。独立进程内仅发起查询的线程可以进入计时点。以下区间均直接计时。

- input 覆盖 `execute/physical/mod.rs` 的 execute_bound，排除下列嵌套区间。含 `scan.rs` 的扫描、投影、协调与少量物理节点初始化和收尾。没有拆开存储读取与投影，也未计入 worker 自身 CPU。SQL 解析、编译等在该区间外。
- `execute/physical/sort.rs` 的 prepare 含键求值、行复制与预算预留。compare 覆盖整个 sort_by，含排序移动。write 包括创建 runs、排空、编码和写完文件。merge 从 `execute/spill.rs` 的 merge_into 调用到最终 flush，含读盘、堆比较和逐行送入输出批次。对无 LIMIT 的外排不逐行读时钟，未独立拆分输出回调。
- 内存排序的 select 包括范围选取和 ChunkGather。分页的 topn 包括键求值、保留前 50 项和出堆，select 包括跳过 30 项、输出 20 项。reply 单独包围物理根节点的结果回调，含转 Cell 和填入 Reply.rows。
- ordered_hash 为 SQL 返回后的完整 Reply SHA-256。hash 在测试侧逐行序列化、按字节排序并对保留全部重复项的序列求 SHA-256。两者均不占 SQL 阶段份额。RSS 为开库至 SQL 返回时的进程高水位，包含启动，不含后续规范化。文件系统页缓存未清空。

**输入分布影响归因。** `seal_blocks` 的 4,000 是每次上限。实际 `storage/column_engine/layout.rs::try_auto_seal_table` 每页最多 256 行，达到本 fixture 的最小阈值 1 即停止。24 次 seal 共 6,144 行进入冷块，其余 93,856 行保持热行。`storage/column_engine/read.rs::scan_hot_rows` 每行交付一个 morsel，`scan_cold_block` 按可见行批次交付。与 93,880 次输入回调一致。扫描 lane 负责冷块，热行仍由协调者处理。不能将此数据当作以冷块为主的负载。

### 复现

在 C-08.2a 同一镜像和 RUSTFLAGS 下，Linux 独立容器使用 8 vCPU、12 GiB VM，nproc 和 available_parallelism 均为 8，cpu.max 为 `max 100000`，memory.max 为 max，Rust 1.97.1。正式二进制 SHA-256 为 `7187ebc831d242474ca74c891d3b024d3abd14b20a11a74676581bce71db618d`。

~~~sh
export CARGO_TARGET_DIR=/cargo-target RUSTFLAGS="-C link-arg=-fuse-ld=lld"
cargo test --offline --locked --release -p mors-kernel --lib --no-run
out=target/c08-2b-sort-phase-attribution/measured
python3 scripts/c08_release.py --phases "$out" /cargo-target/release/deps/mors_kernel-????????????????
python3 scripts/c08_release.py --phases "$out"
~~~

### 分段结果

每组预热 2 次、测量 10 次，16 组全部有效。控制、内存、外排的多重集 SHA-256 均为 `23b15e0f3b0cb4638bac030a6111b0ef4234c8b235a5b7bae4b4b416f01cfbab`。控制查询没有顺序契约，含预热的 48 次出现 29 种有序摘要。两种全排序的完整 Reply SHA-256 同为 `6c2a89acb66ac452dd10ddd41032d6e654d00e2b5a4ea238d382ab65052a026f`。分页等于完整结果切片，四种查询和全部配置的列定义及 schema 一致。

各列依次为阶段墙钟 ms / producer CPU ms / 占 SQL producer CPU 的百分比，分别取样本中位数。后两类 hash 在 SQL 外，不计算占比。空 hook 为每个样本重复 10,000 次的内部区间均值，全部有效样本中位数为 210 ns 墙钟、210 ns CPU，未覆盖完整进出成本。计时扰动保留在原始观测中，没有从 SQL 总耗时倒推阶段值。

|场景|阶段|1|2|4|8|
|---|---|---:|---:|---:|---:|
|sort_control|hash|71.597/71.598/-|69.720/69.722/-|68.551/68.552/-|70.013/70.015/-|
|sort_control|input|600.647/602.444/95.691|622.294/624.126/95.690|594.307/595.454/95.636|595.970/595.601/95.616|
|sort_control|ordered_hash|14.466/14.442/-|14.371/14.342/-|14.297/14.274/-|14.094/14.071/-|
|sort_control|reply|28.519/26.583/4.180|28.916/26.970/4.178|28.108/26.353/4.210|27.873/26.451/4.244|
|sort|compare|22.294/22.272/3.171|21.076/21.052/3.043|21.266/21.245/3.113|20.421/20.391/3.037|
|sort|hash|73.415/73.416/-|72.166/72.164/-|71.400/71.401/-|71.874/71.877/-|
|sort|input|599.476/600.946/89.945|616.800/618.202/90.130|608.313/609.610/89.945|619.591/620.010/90.046|
|sort|ordered_hash|14.691/14.693/-|15.089/15.091/-|14.244/14.245/-|14.354/14.356/-|
|sort|prepare|36.474/34.894/5.184|37.240/35.735/5.223|37.721/36.087/5.216|37.244/36.010/5.288|
|sort|reply|2.888/2.880/0.426|2.783/2.768/0.420|2.936/2.929/0.428|2.882/2.874/0.433|
|sort|select|7.468/7.477/1.114|7.516/7.532/1.063|7.361/7.364/1.088|7.301/7.309/1.057|
|sort_disk|compare|10.078/10.086/1.474|10.493/10.504/1.531|10.447/10.458/1.531|9.869/9.878/1.450|
|sort_disk|hash|62.557/62.558/-|64.631/64.628/-|62.090/62.089/-|63.210/63.210/-|
|sort_disk|input|597.469/599.144/88.704|599.860/601.481/88.434|596.319/597.486/88.579|594.094/594.802/88.707|
|sort_disk|merge|24.775/14.327/2.123|24.741/14.922/2.152|23.818/14.472/2.148|25.194/14.199/2.174|
|sort_disk|ordered_hash|14.030/14.008/-|14.094/14.074/-|14.160/14.139/-|13.834/13.813/-|
|sort_disk|prepare|36.836/35.144/5.163|37.630/36.001/5.241|37.173/35.586/5.138|36.653/35.057/5.211|
|sort_disk|reply|3.757/3.751/0.549|3.854/3.853/0.540|3.667/3.663/0.542|3.518/3.515/0.536|
|sort_disk|write|12.939/12.591/1.857|14.074/14.030/2.044|13.763/13.077/1.890|12.210/12.216/1.816|
|page|hash|0.013/0.013/-|0.014/0.013/-|0.013/0.013/-|0.013/0.013/-|
|page|input|614.642/616.400/95.628|614.978/616.500/95.593|626.296/627.141/95.561|600.078/600.689/95.564|
|page|ordered_hash|0.011/0.011/-|0.012/0.012/-|0.011/0.011/-|0.012/0.012/-|
|page|reply|0.002/0.002/0.000|0.002/0.002/0.000|0.002/0.002/0.000|0.002/0.002/0.000|
|page|select|0.007/0.007/0.001|0.008/0.008/0.001|0.008/0.008/0.001|0.009/0.009/0.001|
|page|topn|29.734/27.949/4.298|29.641/27.821/4.339|30.700/28.801/4.372|29.790/27.776/4.365|

### 墙钟分布和资源

下表为每组 10 次 SQL 的墙钟范围与分位数（ms），按 (n−1)p 线性插值。每次的 requested 和 effective 相等。lane 计实际参与取块的执行者，含协调者，1 档串行 fallback 记 0。峰值许可计同时持有者，两者口径不同。

|场景|effective|范围|p50/p95/p99|RSS KiB|Budget B|lane / 峰值许可|
|---|---:|---:|---:|---:|---:|---:|
|sort_control|1|590.116–714.485|629.761/704.923/712.572|51288–51760|3741162|0/1|
|sort_control|2|586.700–711.861|652.149/705.163/710.521|51652–51928|7184942–7386532|2/2|
|sort_control|4|583.304–702.824|623.445/696.865/701.632|51684–52060|7979760–11010952|4/2–4|
|sort_control|8|579.943–703.852|624.474/703.507/703.783|52056–52424|8143046–11631866|8/2–4|
|sort|1|625.478–797.770|669.516/770.460/792.308|78540–79028|27898928|0/1|
|sort|2|623.086–750.236|688.163/745.763/749.342|78996–79428|27897392–27897904|2/2|
|sort|4|624.992–823.797|676.105/791.247/817.287|78996–79352|27897136–27897392|4/3–4|
|sort|8|630.823–771.576|687.652/763.344/769.930|79296–79600|27897008–27897392|8/3–5|
|sort_disk|1|641.741–830.965|687.241/806.479/826.068|54736–55772|4417642|0/1|
|sort_disk|2|641.550–774.228|692.368/773.816/774.146|54880–55892|7494692–8056660|2/2|
|sort_disk|4|632.768–769.267|683.527/767.540/768.921|55112–56176|8384560–11850298|4/3–4|
|sort_disk|8|636.520–1208.606|683.942/1010.864/1169.057|55176–56104|8097024–12292882|7–8/3–4|
|page|1|580.458–715.865|644.819/711.451/714.982|42784–43824|3746762|0/1|
|page|2|576.275–713.464|645.117/701.794/711.130|43036–44064|7189760–7388036|2/2|
|page|4|584.254–855.511|657.664/786.634/841.735|42912–44244|7210318–11651835|4/2–4|
|page|8|590.156–711.057|630.274/704.880/709.822|43416–44576|8013368–11023034|8/2–4|

每次外排 43 个 run、4,715,792 B（42 次阈值写入和末批），其余没有 spill。每档 40 个有效样本缓存命中 3,840 次，锁等待依次为 0、20、24、21 次，未命中、错误和取消均为零。CPU waiter 次数和时间为零。所有样本 Budget、spill 和活跃许可归零，专用临时目录为空。独立窄测核对取消 1317、溢写或预算失败 1037 和重跑。

建库 21.72 s，含冷表写入 12.96 s 和 seal 266 ms。有效样本每次复制 13.58–24.59 ms、进程启动 2.01–7.40 ms、开库 31.44–100.68 ms，均不计入 SQL。8 档外排第 3 号样本墙钟 1,208.606 ms，input 1,050.601 ms，merge 31.487 ms。保留该长尾，未将其归因为归并或特定系统事件。

### 计时扰动与决策

额外使用同一二进制、独立重建的同规则 fixture，单 worker 交替开关阶段计时，每对复制同一库并校验结果相同。每组排除前两对，保留 10 对。下表是 SQL 墙钟中位数，单位 ms。末列先逐对求差再取中位数。关闭计时仍有未激活的测试入口。

|场景|关|开|配对差|
|---|---:|---:|---:|
|sort_control|630.841|683.295|58.242|
|sort|670.667|733.398|62.192|
|sort_disk|684.264|738.155|51.661|
|page|618.322|672.252|47.750|

计时扰动不可忽略，尤其影响每次输入都触发的 prepare、topn 和控制组 reply。控制组直接物化 93,880 批，全排序先重新组批再物化 98 批，不能把二者 reply 数值之差解释为物化收益。CPU 和墙钟由两只时钟先后读取，频繁切换时个别区间累计 CPU 可略高于墙钟。分位数也不具可加性。配对差不用于校正单个阶段。

**暂不进入 ORDER BY 生产并行化设计。** 四个 worker 配置下，输入阶段分别占内存排序 producer CPU 的 89.9%–90.1%、外排的 88.4%–88.7%。内存 sort_by 仅占 3.0%–3.2%，外排写入和归并各约 2%。仅输入扫描观察到多 lane，排序、Top-N、写 run、归并、选择与 Reply 均由 producer 执行。下一步优先对照相同数据的热行主导与充分封块两种布局，记录实际冷热行数和批次，用较低频率计时区分热行读取、投影和批次交付。当前不能把整个 input 归给某一子步骤。没有生产前后或跨负载对照，不推断通用加速、调度公平性或 FIFO。

## C-08.2c 热行与冷块输入归因（2026-12-24）

### 复现实验

从 `f12a63f907b099e518eb1930e4a8e2177d756582` 接续。沿用 C-08.2b 的四项 SQL、生成公式、256 KiB 强制外排阈值和容器参数。DuckDB `c3bea7d6` 的 `physical_order.cpp` 区分 Sink、Finalize 和 GetDataInternal，`src/parallel/pipeline.cpp` 由 PipelineTask 驱动。MatrixOne `f964de9b` 的 `pkg/sql/colexec/{order/order,mergeorder/order,mergeorder/spill}.go` 和 `pkg/vm/pipeline/pipeline.go` 分开批次消费、归并、溢写和执行生命周期。这里只对照阶段和资源归属，保留 mors 同步回调、Budget 和 permit。

~~~sh
export CARGO_TARGET_DIR=/cargo-target RUSTFLAGS="-C link-arg=-fuse-ld=lld"
cargo test --offline --locked --release -p mors-kernel --lib --no-run
out=target/c08-2c-hot-cold-input-attribution/measured
python3 scripts/c08_release.py --phases --layouts "$out" /cargo-target/release/deps/mors_kernel-????????????????
python3 scripts/c08_release.py --phases "$out"
~~~

每布局建库一次并停止后台维护，关闭后逐次复制到容器临时目录，独立进程开库。每档 2 次预热、10 次计入统计，轮换 worker 和布局先后。未清空文件系统页缓存。复制、启动、开库、结果校验和哈希均在 SQL 计时外。无序控制组用完整多重集，两个全排序比较有序 Reply，分页比较完整排序的 [30,50) 切片。另按整数序列独立重建 100,000 对值，NULL 在前，保留重复项，逐样本核对结果、列和 schema 哈希及资源归还。

### 计时口径

- `input` 是 execute_bound 扣除嵌套阶段后的剩余时间。冷段从 with_worker 外层到扫描收尾，含块游标、可见性、读块、等待与通道交付，扣除嵌套的整个 scan_hot_rows。热段含热行遍历、解码和同步交付。两段均扣除直接计时的 compare、write 等嵌套区间。阶段表将抽样子项加回父段，父段包含输入物化和下游逐批回调，不能把整段当成纯存储 I/O。
- `decode` 覆盖 producer 的 scan_morsel，包括按列解码、检查与构建输出块。`projection` 覆盖 ProjectOp 的槽投影和释放输入块，在交给 sink 前结束。冷块 worker 也会解码，其 CPU 不在此项内。prepare、控制组 reply、分页入堆与这两项按层计数，从第一次开始每 256 次热回调或 5 次冷回调计时一次。表内 est 为样本均值乘实际调用次数，属于父段内部估计，不能与父段相加。短回调含时钟切换开销，首次解码、分配和固定抽样位置可能造成偏差。
- compare 包围 sort_by，write 包含建立、编码和写 run，merge 含读 run、堆归并和输出组批。select 为内存排序和分页的范围选取与收集，分页单列的 topn 为最终出堆。非控制组 reply 为物化最终 Reply。以上区间按 C-08.2b 实测，子阶段暂停父阶段。
- 墙钟使用 Instant。阶段 CPU 使用 CLOCK_THREAD_CPUTIME_ID，SQL producer 总 CPU 使用 RUSAGE_THREAD，均不包含 worker CPU。全进程 RUSAGE_SELF 的 user 与 sys 包含 worker 及其他线程，差额不能精确当作 worker CPU。单路回退的 workers_used 记 0，由协调者执行。并行时按实际取块计 lane，含协调者。effective_workers 表示池上限。

### 分布和结果

Linux aarch64，8 vCPU、12 GiB VM，Rust 1.97.1，镜像 `4a83c0d0662e`，二进制 SHA-256 `43c8d802ebe3d392c84c3325ca69919864b8e4169101412ba59136e8d2aa48f0`。两组各 seal 24 次，max_rows 均为 4,000。hot-heavy 的行、字节阈值均为 1，首个 256 行页面即满足条件。cold-heavy 将测试调用的两个阈值提到 4,000 行和 16 MiB。以下为每次 scan_morsel 实际交付的行数、次数和去重块 ID 数，包含 worker。无谓词，投影与下游输入批数分别核对。

|布局|hot_rows|cold_rows|cold_blocks|hot_morsels|cold_morsels|输入批数|有效样本 workers_used（上限 1/2/4/8）|
|---|---:|---:|---:|---:|---:|---:|---|
|hot-heavy|93,856|6,144|24|93,856|24|93,880|0 / 2 / 4 / 7–8|
|cold-heavy|4,000|96,000|24|4,000|96|4,096|0 / 2 / 4 / 8|

320 次有效查询、64 次预热、96 次额外单路关闭阶段计时的校准查询全部通过。两布局强制外排均为 43 个分区、4,715,792 字节。每次 Budget、spill、active permits 归零，专用目录为空。另测取消 1317、溢写预算错误 1037、清理和重跑。

下表为内存排序各项 CPU 中位数（ms）。热段和冷段含同步 prepare。decode、projection 是段内抽样估计，按热/冷列出。全进程列按每次 user+sys 取中位数。

|布局|上限|热段|冷段|decode 估计|projection 估计|producer|全进程|
|---|---:|---:|---:|---|---|---:|---:|
|hot-heavy|1|563.88|3.57|54.71 / 0.87|28.16 / 0.01|597.78|700.50|
|hot-heavy|8|567.18|1.60|54.27 / 0.17|28.11 / 0.01|599.66|708.60|
|cold-heavy|1|18.02|25.45|2.44 / 2.99|1.21 / 0.03|72.27|72.45|
|cold-heavy|8|18.07|13.06|2.52 / 0.44|1.19 / 0.04|59.99|76.66|

无排序单路控制组的热段/冷段分别为 557.85/2.98 和 17.71/16.82 ms，含逐批 reply。即使冷块交付 96% 的行，剩余 4,000 次热回调仍占控制组 producer CPU 约一半。分页两组的 select 都低于 0.1%。下表为各档逐样本阶段 CPU 占 producer CPU 百分比的中位数范围。各分位数不可相加。

|布局及查询|prepare 估计|compare|write|merge|select|
|---|---:|---:|---:|---:|---:|
|hot-heavy 内存|12.8–12.9|3.2–3.4|—|—|1.1|
|cold-heavy 内存|16.0–19.6|26.8–33.1|—|—|7.6–9.3|
|hot-heavy 外排|5.4|1.5–1.6|1.8–1.9|2.3–2.4|—|
|cold-heavy 外排|11.2–14.3|10.8–13.3|9.8–12.0|19.4–24.4|—|

**观测限制。** 每样本 10,000 个空区间，分组中位数约 0.20 μs/次。单路保留计数，交替开关计时，按控制/内存/外排/分页顺序，墙钟配对差中位数（ms）为热组 +11.426/+4.536/+8.594/+13.263，冷组 +0.161/+0.755/−0.332/+0.525。配对差包含运行波动，未扣除计数成本。热组单行投影的估计均值约 0.30 μs，接近空区间。固定间隔也可能命中周期性分配，尤其不能用 prepare 估值反推纯读取时间。证据目录 `target/c08-2c-hot-cold-input-attribution/` 保留阶段表、原始样本与校准。

**仍暂缓生产 ORDER BY 并行化。** 内存 compare 在两种布局均约 19–20 ms，冷块组输入成本较低，compare 和外排 merge 的占比已不可忽略。占比只描述本次 10 万行、两列整数、24 块及上述缓存条件。没有跨规模、宽键、不同运行段数量下的稳定瓶颈证据，也没有并行方案的额外内存、协调与归并成本对照。下一步先验证这些变量，不从本轮推断生产性能收益。

## C-08.2d 排序成本敏感性（2026-12-24）

### 比较范围与复现

以 `c49ac3ec1f393ff59b912a47dc7ae25886d29fc0` 加本轮测试为基线。沿用 2c 的阶段边界。另核对 DuckDB 同版本的 `src/execution/operator/order/physical_top_n.cpp`，将分页入堆、出堆和全量排序分列。MatrixOne order、mergeorder、spill 和 pipeline 仅用于核对消费、归并和调度边界。

~~~sh
export CARGO_TARGET_DIR=/cargo-target RUSTFLAGS="-C link-arg=-fuse-ld=lld"
cargo test --offline --locked --release -p mors-kernel --lib --no-run
out=target/c08-2d-sort-sensitivity/measured
mkdir -p "$(dirname "$out")"
python3 scripts/c08_release.py --phases --sensitivity "$out" /cargo-target/release/deps/mors_kernel-????????????????
python3 scripts/c08_release.py --phases --sensitivity "$out"
~~~

- 每个规模、键型和布局各建一次合成库，关闭后逐样本复制，独立进程开库。控制、内存、少 run、多 run、分页均投影 k,v，排序均按 k,v 升序。页取 OFFSET 30 后 20 行。沿用 2c 的整数序列，k 每 19 行为 NULL，其余取 i % 251，v 取 i % 97。文本 k 是左补零到 16 或 64 字节的十进制 ASCII，分别声明 VARCHAR(16)、VARCHAR(64)。非空键等值关系和顺序保持，投影的解码、复制、哈希和外排编码成本也随宽度变化。只在同型内比较完整 Reply、列定义、schema、多重集及分页摘要。逐次按整数公式独立重建，保留重复行，控制组只对行值多重集作顺序无关比较。
- 内存组测试阈值 128 MiB，避免默认 12 MiB 在大输入或文本上触发外排。少 run 阈值为行数乘 32 字节，多 run 为 256 KiB。实际 run 取 partitions，并与写入次数和中途刷盘次数加一互证。merge 含读、堆归并和组批，外排没有单列 select。输出批数按 reply 回调计。Budget 是记账峰值，不代表进程 RSS。
- 10 万 INT 测 1/2/4/8 worker，其余只测 1/8。未测 2.5 万和 40 万的文本键，也未测筛选组的 2/4 worker，不能推断规模与键宽的交互或中间档曲线。每组轮换 worker、布局顺序，预热 2 次，统计 10 次。单路另交替开关计时。复制、启动、开库、结果哈希均单列在 SQL 墙钟外。未清文件系统页缓存，冷块描述存储布局。

### 实测分布和外排

Apple M5，独立 Colima Linux aarch64，8 vCPU、12 GiB，cpu.max 为 `max 100000`，memory.max 为 max。Rust 1.97.1，镜像 `4a83c0d0662e`，Release 测试二进制 SHA-256 为 `0ad9606e0e1a92726ea9ef80ed282614f7e42516bab7ee5ec7794c3f717e16cc`。以下是 scan_morsel 实际交付。每个热 morsel 恰好一行，块数按冷块 ID 去重。10 万行三种键型的分布一致。

|行数|布局|热行及热 morsel|冷行|冷块|冷 morsel|输入批次|
|---:|---|---:|---:|---:|---:|---:|
|25,000|hot-heavy|21,928|3,072|12|12|21,940|
|25,000|cold-heavy|1,000|24,000|12|24|1,024|
|100,000|hot-heavy|93,856|6,144|24|24|93,880|
|100,000|cold-heavy|4,000|96,000|24|96|4,096|
|400,000|hot-heavy|375,424|24,576|96|96|375,520|
|400,000|cold-heavy|16,000|384,000|96|384|16,384|

两种布局各档 worker 实测如下。内存组均为 0 run、0 字节。少、多 run 两档各写出表中相同的字节数。worker 上限 1/2/4/8 对应实际取块 lane 为 0/2/4/6–8，单路由协调者执行。全排序输出批数如下，控制组等于输入批数，分页 1 批。

|行数|k|少 run|多 run|每次外排字节|全排序输出批次|
|---:|---|---:|---:|---:|---:|
|25,000|INT|4|11|1,178,960|25|
|100,000|INT|4|43|4,715,792|98|
|400,000|INT|4|171|18,863,168|391|
|100,000|VARCHAR(16)|4|49|6,989,480|98|
|100,000|VARCHAR(64)|6|66|16,084,232|98|

### 瓶颈是否稳定

下表为各 worker 档内逐样本阶段 CPU 除以 producer CPU 后取中位数，再列所测档位范围（%）。热、冷分别指 hot-heavy、cold-heavy。少、多 run 两列均指外排。

|行数和键|热内存 compare|冷内存 compare|热少 run merge|热多 run merge|冷少 run merge|冷多 run merge|
|---|---:|---:|---:|---:|---:|---:|
|25,000 INT|3.3–3.4|17.4–21.1|2.2–2.3|2.6–2.7|10.4–12.9|12.7–15.6|
|100,000 INT|3.9–4.1|23.8–28.2|2.1|3.0|12.0–14.5|17.4–21.4|
|400,000 INT|4.6–4.7|26.8–32.2|1.9–2.0|3.3|9.9–12.1|19.4–23.7|
|100,000 VARCHAR(16)|4.2|24.2–28.6|2.4|3.4|12.4–15.1|18.4–23.0|
|100,000 VARCHAR(64)|4.0|27.9–33.3|2.5|3.4|17.2–20.5|23.5–28.6|

**仍暂缓生产 ORDER BY 并行化。** 热组内存排序的热扫描段（含同步交付）占 producer CPU 的 92.2%–93.6%。冷组内存 compare 随 INT 规模增加占比上升。40 万行冷组从 4 到 171 个 run，compare 从 19.7%–23.6% 降到 9.2%–11.4%，merge 占比上升。64 字节键冷组的多 run merge 占比最高，同时写出字节和 run 数都变了。以上是当前机器、容器、缓存条件和合成分布内的局部观察。没有跨布局和外排档位持续主导的排序阶段，也未实测并行开销或生产收益。

### 校准和验收

阶段 CPU 用 CLOCK_THREAD_CPUTIME_ID，SQL producer 用 RUSAGE_THREAD。RUSAGE_SELF 覆盖全进程，包括 worker 和其他线程，不能把差额归给 worker。沿用 2c 的热 256、冷 5 次回调取一次，从首次开始。est 列按全部调用数外推，包含在父段内，不可叠加。短回调受时钟开销、固定位置和首次分配影响。50 组单路配对中，各组 10 次开减关墙钟差的中位数为 −28.296 至 +40.356 ms，组中位数的中位数为 +0.558 ms。每次计时样本另测 10,000 个空区间，单路各组每个空区间墙钟中位数为 196.1–214.1 ns。配对差含运行波动，关闭计时仍保留交付和输出计数，未扣减校准值。

MySQL 客户端窄测覆盖三种键、控制/排序/分页、直查/SQL PREPARE 后执行/二进制预处理后执行，共 27 次。正式内核测量 120 组，1,200 次计时、500 次关闭计时和 340 次预热，逐次核对结果与资源。Budget、spill、active permits 均归零，专用目录为空。原始 stdout、stderr、退出码、JSON 和二进制摘要在 `target/c08-2d-sort-sensitivity/measured/`。上级目录的 benchmark-summary.md、phase-summary.md、calibration-summary.log 和 verification.md 分列资源、阶段、配对和门禁。

## C-10 ORDER BY 成本估算与计划选择（2026-12-25）

**选择不改生产路径。** 保留冷块并行扫描、producer 排序、现有外排和 Top-N 分流。冷块大输入值得继续观察，但没有证据证明拆分和重组后能稳定缩短整条 SQL。这个决定只覆盖排序并行度，不引入优化器规则，也不关闭其他基数估算和访问路径工作。

### 从基线到可并行时间

- 2a 的 10 万行内存排序和外排，8/1 worker 墙钟比分别为 1.002、1.006。2b 补齐同投影对照，输入占内存排序 producer CPU 的 89.9%–90.1%，且控制组和排序组的输出批数不同，不能用两条 SQL 相减估算排序。2c 固定 10 万行后，热、冷两组比较都约 19–20 ms，但输入分别交付 93,880、4,096 批。2d 因此同时按布局、规模、键宽和 run 数判断。
- 沿用上节 2d 的机器、二进制和阈值。复核本机主工作树 target 下 2a、2c 的 benchmark-summary.md 和 2d 的原始样本。2b 原始目录未找到，使用本 ADR 的 2b 汇总。2d 的 120 组计时样本全部通过资源归还检查，按2d 复现段的汇总命令重建的三份表与归档一致。
- 取 2d 的 8 worker 上限作为**已有扫描并行**基线。对 measured 下每个形状的 on 目录取 effective=8、rep=2–11 的 JSON。T 为 wall_ns，C、W、M 分别取 phases 中 compare、write、merge 的第一个数（独占墙钟 ns，缺项为零）。换算为 ms。输入交付、键准备、内存 select、Reply 及其他剩余时间保持不变。只使用直接计时，排除抽样子项和 SQL 外的哈希。此处与上节 CPU 占比的分母不同。

假设参与排序的有效并行度为 p，工作量固定且均分。每个样本的模型时间为 `T − (1 − 1/p) × F + H`。局部方案只拆比较，F=C。全量方案再拆写段及归并，F=C+W+M。H 包括新增合并、排队、同步、负载不均及额外 I/O 等净耗时。只有 H 小于被省下的时间才有收益。p=1、2、4、8 对应可省 F 的 0、50%、75%、87.5%。这里的 p 是假设，不能用扫描 lane 数代替。全量模型连 I/O 等待和归并组批都按比例缩短，尤其乐观。

下表各列独立取中位数。末两列是 p=4 时逐样本计算的开销临界值（ms）及占 T 的比例，不能直接加总前几列的中位数。内存路径没有既有归并可加速，拆段后的新归并全算入 H。

|布局、行数、键|run|T|C|W|M|局部 ms / %|全量 ms / %|
|---|---:|---:|---:|---:|---:|---:|---:|
|热 10 万 INT|0|465.02|18.70|0|0|14.03 / 3.00|14.03 / 3.00|
|冷 10 万 INT|0|68.18|18.71|0|0|14.03 / 20.49|14.03 / 20.49|
|冷 2.5 万 INT|11|20.56|2.04|2.92|3.82|1.53 / 7.49|6.27 / 31.31|
|冷 40 万 INT|0|313.78|98.35|0|0|73.76 / 23.94|73.76 / 23.94|
|冷 40 万 INT|4|326.09|75.65|60.79|39.29|56.74 / 17.36|131.25 / 39.98|
|冷 40 万 INT|171|292.33|30.92|27.96|84.04|23.19 / 7.94|109.57 / 36.71|
|冷 10 万 VARCHAR(16)|49|96.65|8.98|9.60|29.50|6.73 / 6.95|36.62 / 37.88|
|冷 10 万 VARCHAR(64)|66|92.02|8.85|11.51|35.83|6.64 / 7.37|42.41 / 46.17|
|热 10 万 VARCHAR(64)|66|669.26|10.60|17.01|35.09|7.95 / 1.18|46.45 / 6.97|

40 万冷组多 run 的归并更贵，整条 SQL 的 p50 却更低。4 和 171 个 run 的 p95 分别为 616.823、343.570 ms，每组仅十次。不能按单段占比选阈值，也不能用单路校准差（−28.296 至 +40.356 ms）抵扣八路耗时。以上没有测得候选计划的 H 或加速比。

### 资源和调度如何改变选择

1. **内存。** [SortOp](../../crates/kernel/src/execute/physical/sort.rs) 为行负载和向量容量申请 Budget，按已缓冲负载或剩余预算触发外排。[默认阈值](../../crates/kernel/src/execute/physical/mod.rs) 为 12 MiB，余量检查为 10 MiB。两列 INT 负载估算每行 112 B，40 万行共 44,800,000 B，2d 的 128 MiB 内存组不能代表默认选择。若四路各自沿用 12 MiB，名义负载阈值合计变成 48 MiB。平分同一阈值则每路仅 3 MiB，须重算实际 run 数。并行准入要在同一 Budget 下同时容纳在途批、键行、向量扩容、排序临时空间、缓冲、堆和有序输出，按生命周期计算峰值，不能按线程复制额度。
2. **账本边界。** 40 万冷组八路内存、4、171 个 run 的 Budget 峰值最大值分别为 179,573,972、95,745,340、71,762,114 B，进程 RSS 最大值为 195,984、102,448、99,320 KiB。Budget 含扫描等共同开销。当前 drain 转交键行时行票据释放，写前也释放容量票据。[外排实现](../../crates/kernel/src/execute/spill.rs) 的文件缓冲没有单独申请这些票据。不能从账本归零推断所有分配已覆盖，异步交接还要延长在途数据的记账期。
3. **外排。** R 个非空 run 各持一个读文件和 64 KiB 缓冲，另有最多 R 个堆头。4、66、171 路读缓冲分别为 0.25、4.125、10.6875 MiB，四个并发写缓冲合计 256 KiB。按堆归并估算每行比较量级随 log₂R 从 2 增至约 7.42（4 到 171）。40 万 INT 两档均写 18,863,168 B 记录。按完整读回一次计，逻辑读写约 37,726,336 B，若增加一轮全量中间归并再增同量，未计文件头和缓存影响。若四个范围各重开全部 171 段，仅读缓冲就需 42.75 MiB、684 个读句柄。两种代价分别对应分轮和复制读者的假设。
4. **调度。** [CpuPool](../../crates/kernel/src/execute/scheduler.rs) 默认上限 2，with_worker 在上限 8 时为协调者另建 7 条 lane，每条任务和结果通道容量各 1。2d 的 1,200 次计时中 CPU 许可等待计数和时间均为零，但 171 段冷组八路活跃许可峰值只有 3–4。若每段交接一次，需 171 次投递和 171 次结果回收。局部方案 23.19 ms 平摊每段约 136 μs，包含所有新增开销。四路处理 171 段时至少一路承担 43 段，扫描占用许可时还要降并行度。不能持许可等待子任务或为排序另开独立额度。
5. **取消。** 早期 12,000 行排序闸门从取消到结束为 128,875 ns，仅一次受控观测。当前逐行准备与归并出堆检查取消，sort_by 比较器和 write_run 编码循环内部没有取消点，归并首行前还要初始化 R 个读者。40 万冷组内存一次比较阶段中位数 98.35 ms，提示轮询空窗，不能当作取消延迟上界。并行取消耗时需计停止派发、唤醒、最慢在途任务到检查点、回收结果和清理文件。四路需等至多四个执行中的排序任务退出，另清空排队项。并发尾延迟未知。

### 实现对照与取舍

- DuckDB [PhysicalOrder](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/execution/operator/order/physical_order.cpp) 分离本地 Sink、Combine、Finalize 与输出。[Sort](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/common/sort/sort.cpp) 按临时内存预留和线程数限制 run，归并另估分区缓冲和并行度。可借鉴共享额度和分阶段限流。mors 同步回调没有现成的并行分区输出契约。
- 固定 MatrixOne [order](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/order/order.go) 攒批后排序发送，[mergeorder](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/mergeorder/order.go) 选择内存归并或[溢写](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/mergeorder/spill.go)，处理键列与负载。可借鉴分段交接和独立评估归并，不能直接套用其批大小、文件服务或并行度。

|计划|能改变的阶段|决定|
|---|---|---|
|不改生产路径|沿用扫描调度和单路排序，增量开销为零|采用。保留现有单核瓶颈，避免在热行主导场景增加交接和归并|
|局部并行|内存按连续区间拆分，外排按既有 run 分工。producer 按原序接收、写段和归并|暂缓。冷组大内存排序最值得先验证，多 run 时写入和堆归并仍串行，新增合并可能吃掉全部时间余量|
|全量并行|在局部方案上并发写段、按键范围并行归并，按范围有序交付|暂缓。宽键外排有较大理论空间，但需处理重复键跨界、偏斜、文件并发、背压与失败清场，缺少净收益证据|

**重新评估条件。** 先由实际慢查确认布局、行数、键宽、可用预算及外排频率。若冷块大排序反复主导，先在相同 Release 环境、相同输出和默认阈值下对照现状与局部方案。只有写出或归并仍为主要瓶颈才评估全量。按 1/2/4/8 worker、单查和竞争负载复测，记录排序任务实际命中、阶段墙钟、CPU、p50/p95、吞吐、峰值 Budget/RSS、文件数和读写量。要求端到端改善可重复且超过校准与运行波动，热组、小输入及并发尾延迟无可复现回归。证据不足维持原计划，禁止按样本名称或固定行数分流。

保持同一快照及表达式求值次数，核对 NULL、升降序、多键、同键不同负载、重复行和完整有序结果。内存稳定排序与外排同键按原 run 序归并，不能依赖任务完成顺序。LIMIT 0 保留输入执行，非零 LIMIT 且 OFFSET 加 LIMIT 不超过 16,384 时沿用独立堆及其同键规则，2d 的 30+20 分页不计入 F。验证分界两侧、直查和两种预处理的结果与元数据。小预算、写失败、取消和提前停止逐阶段注入，核对 1037、1317、原始错误优先级、取消到回收的分位数、许可和账本归零、目录为空及同会话重跑。

## C-08.2e 内存 Hash Join 按桶结束构建（2026-12-25）

从 `ee3db3db` 起比较。参考 DuckDB `c3bea7d6` 的 `src/parallel/task_executor.cpp`、`task_scheduler.cpp`、`physical_hash_join.cpp` 和 `physical_comparison_join.cpp` 的局部状态与任务收尾，以及 MatrixOne `f964de9b` 的 `pkg/vm/pipeline/pipeline.go`、`pkg/vm/process/process2.go`、`pkg/sql/colexec/hashjoin` 和 `pkg/container/{batch,vector}` 的批次所有权与取消边界。mors 继续复用 scoped worker、共享 CPU 许可和同步 sink。

### 归属与失败

- `HashJoinOp::finish_memory` 覆盖直接探测与反向过滤缓存两种内存入口。顶层已保留至少 8192 条 build 记录、协调器可借用且池上限大于 1 时，`CompactHashTable::finish_build` 按连续桶段分工。每个 worker 一段，producer 一段。8192 是避免小表起线程的初始下限，未实测盈亏平衡点。嵌套查询借外层许可，保持串行。扫描可能已释放自身许可，顶层 pause 在独立调度后恢复调用前的持有状态。
- 插入及扩容按哈希模桶数头插，每个条目只属于一个桶。反转整条链恢复重复键的插入顺序。不同段独占桶头，通过等宽 AtomicU32 修改互不相交的 next 链接。Relaxed 读写只在各自链内发生，线程 join 后才发布 Ready。Entry 仍为 16 字节，复用表的 Budget 票据，任务只带借用切片和停止信号。无需复制表、为结果排序或分配第二套 gather。固定种子测试逐键核对 4096 条四重匹配链、嵌套回退和预算峰值。
- producer 继续做插入与去重、过滤器收集及发布、probe、残余谓词、匹配标记、未命中补行、输出和 LIMIT。NULL 处理、表达式求值和 Reply 物化时点不变。并发插入会影响扩容和溢写触发，分片探测会引入有序缓冲与提前求值。所有 spill 分区和递归叶子仍串行，共用原 SpillReservation。ORDER BY 主体和关联子查询主体保持原路径。
- 取消、worker 错误或 panic 退出时表保持 Failed。沿用 scheduler 的真实错误优先、stop 唤醒、通道排空和作用域回收。预算不足及注入 worker 资源错误返回 1037/HY001，取消返回 1317/70100，可在同 Session 重跑。panic 返回致命 1105/HY000，原 Session 拒绝重跑，重开引擎后验证成功。未改变致命错误策略。

### 验证与限制

Linux aarch64、Rust 1.97.1、4 vCPU，按 C-08.2a 的 24,000 行 build 和 32,000 行 probe 生成规则，逐进程复制合成库，每组预热 2 次、测量 10 次。候选 Release 测试二进制 SHA-256 为 `eef0c3506a7084ebf9ea72e0015db4b5dd5b82b3c5d0e403237d712f0765ea0a`。下表为含 ORDER BY 的查询墙钟中位数，单位 ms。实际路数含参与的 producer，串行回退记 0，扫描均为 0。

| 请求 | 生效 | 内存建表路数 | 内存修前 → 修后 | 强制 spill 修前 → 修后 |
|---|---|---|---|---|
| 1 | 1 | 0 | 280.68 → 286.24 | 298.33 → 298.57 |
| 2 | 2 | 2 | 257.74 → 261.09 | 273.20 → 277.94 |
| 4 | 4 | 4 | 259.74 → 261.37 | 273.27 → 272.45 |
| 8（截断） | 4 | 4 | 259.93 → 261.54 | 272.50 → 274.20 |

8 路未验收。强制 spill 路数为 0，64 分区共 1,168,432 字节。两路径各返回 45,566 行，三项哈希与基线一致。内存与 spill 的 Budget 峰值分别为 15,473,044 和 13,965,808 字节。额外分段采样中，1/2/4 路建表收尾墙钟中位数为 113/203/206 微秒。4 路三项 worker 任务合计 CPU 中位数约 254 微秒。并行覆盖的工作量很小，含线程调度的收尾用时增加，本组未显示端到端提速。不能外推至其他规模或机器。

`c08_hash_join_matrix` 独立进程测试保持热层输入，排除并发冷块交付顺序影响。Inner、Left、Right、Full、Semi、Anti 在内存和 spill 上核对完整结果、元数据、NULL、重复项、未命中、残余和 LIMIT。多对多结果 37,973 行，两路径多重集哈希相同。每次检查 Budget、spill、许可归零及专用目录为空。小表旧审计继续断言串行。测试记录按 join_tasks 与 scan_lanes 区分主体和扫描，正式 Release 汇总拒绝用扫描代替建表任务。证据索引见工作树 `target/c08-2e-hash-join/report.md`。全量 `make check-docker` 复验退出 0。

## C-08.2f 热层 Hash Join 的 CPU 归因（2026-12-25）

**保留 C-08.2e 的生产路径。** 在 `0f0a8780` 上去掉 ORDER BY，用独立生成的双列结果校验 45,566 行。4 路配置下，热层输入交付占 producer CPU 的中位数为 85.96%，建表插入所在区间与探测区间合计仅 6.39%。[基线与反例证据索引](../benchmarks/c08-2f-hash-join.md) 记录口径、重复样本和复验结果。

### 任务边界

`HashJoinOp::execute` 从 build 子计划接收批次。普通 Inner 先收集范围及 Bloom，`ingest_build_chunk` 在批次前后判断 spill，`CompactHashTable::build_inner` 编码、哈希、按需去重并写入条目和 payload。完整 build 后发布过滤器。反向过滤先保存或分区 probe，发布后读取 build，再进入 `finish_join_with_probe`。内存路径仅 `finish_build` 可以按桶段并行恢复链顺序。

Ready 后 `probe_chunk_into` 调用 `Probe::run_inner` 和 `visit_matches`。producer 同步读取 payload、组批，持有残余表达式 scratch、外连接匹配位图和下游 sink。Inner 保留所有配对，Left/Full 补未匹配 probe，Right/Full 按 build 行号补行。NULL 键不等值命中，残余通过后才记录有效匹配。Semi/Anti 按每条 probe 的存在性输出，仅无残余时允许原有建表去重。LIMIT 仍在原消费链停止。分区、递归及叶表均串行，维持原删除顺序与 SpillReservation。

### 取舍

- **排除局部 build 表。** 合并时局部和目标 keys、entries、payload 会同时占用 Budget。原判断比较表容量与阈值，并检查剩余预算是否低于 16 MiB 和两倍表容量加 2 MiB 的较大者。恰在边界时，新增在途票据会提前触发 spill。两段各 2049 个同键可分别建表，按序合并时第 4097 个才触发 1037。并发错误的完成顺序不能替代原插入顺序。
- **评估后暂缓分块 probe。** 最窄候选为非嵌套、内存已就绪、无残余、无提前停止的 Inner。worker 可借只读表，持有带票据的输入和局部键缓冲，按输入序号提交。producer 按提交顺序 drain，再按行号和 FIFO 链输出，消费完归还输入与结果票据。拒绝让 worker 直接写共享 sink。每 lane 仅一个结果槽仍可能很大，1024 行各命中 4096 次，按每对 8 字节已达 32 MiB。只回传首命中虽可省空间，续链及组批仍留在 producer。
- **调度和错误。** 热层样本 56,000 行交付了 56,000 个输入批。直接扫描在持有协调器可变借用时调用 sink，不能于回调中再借一次；跨批攒任务则延长输入票据寿命。LIMIT、可能停流的 sink、外侧补行、共享位图、残余、Semi/Anti、嵌套和 spill 均不宜预取。较晚输入的错误不能抢先于前批输出或触发在停止点之后。原调度器在失败时广播 stop、唤醒等待者并 join，释放 CPU 和局部票据后才能销毁共享表；已发布的真实错误优先于派生 stopped。
- **性能证据。** 4 路计时样本的 probe 区间含组批，CPU 中位数 10.20 ms。即使整段无开销四等分，估算只省 7.65 ms。关闭分段计时的墙钟绝对中位差为 17.14 ms。计时开销与样本波动均不可忽略。没有证据支持在该输入上增加并行任务，未实施候选，未测得修前修后收益或退化。其他数据分布、宽键、冷层输入和实际 8 路需独立测量。

设计对照 DuckDB `c3bea7d6` 的 `src/execution/operator/join/physical_{hash,comparison}_join.cpp`、`src/parallel/task_{executor,scheduler}.cpp`，以及 MatrixOne `f964de9b` 的 `pkg/sql/colexec/hashjoin`、`pkg/vm/{pipeline,process}` 和 `pkg/container/{batch,vector}`。参考其局部状态、阶段发布、错误汇集及批次回收边界，保留 mors 的同步回调和共享许可。

## 2026-12-29　外排顺序、文件缓冲与窗口排序

无界排序以输入顺序打破同键平局。每轮只合并连续的有序段，按原顺序组成下一轮。每个段内已经稳定排序，归并堆用本轮段号打破平局，因此跨轮仍保持原顺序。混合存放新旧两轮会使 65 段的第 65 段跑到前面。保留单独的 Top-N 同键规则和窗口序号。按[固定 MO 的 reduceSpillRuns](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/colexec/mergeorder/spill.go#L946-L963)分轮，保留本机 64 路上限与按剩余预算缩减路数的机制。此选择只借鉴分轮方式，不推断 MO 同键顺序。

借鉴 [DuckDB 对排序阶段用量的分配](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/common/sort/sort.cpp#L350-L368)。文件读写缓冲在分配前取得语句预算，跟随实际读者或写者释放。归并一次预留整组读者和必要的中间写者，避免重复计费。普通分区缓冲允许缩小至 4 KiB，仍不足时报 1037。COUNT DISTINCT 单独保留桶目录和记录额度。磁盘额度仍由 SpillReservation 负责。这一范围不包括所有编解码暂存及排序工作区。

单窗口大段排序复用上文的共享 CPU 许可和有界任务队列。生产线程参与分块排序，等待期间归还许可，全部任务退出后在许可内完成最终排序。嵌套执行和上游扫描正在借用协调者的回调只用当前线程，避免重复借用或持有许可等待额外许可。取消或出错时回收所有任务，保留会话复用能力。此处只约束资源与结果，不作提速声明。

CPU 许可按入队次序发放。多份许可同时归还时，后面的等待者可能先于队首醒来，发现轮不到自己就再次睡眠。队首获准后如果仍有空位和排队者，须唤醒下一批竞争者重新判断队首。用四份许可同时归还的反例验证，所有等待者必须在任一新许可被归还之前获准。取消队首和单份许可的先来先服务规则不变。

读取分区时用写入阶段记录的最大行长和总字节限制分配。单路的文件缓冲与一条记录共享预算，大行超过默认 64 KiB 时须预留整条记录。归并按各路实际需求求和。打开时校验文件长度，读取时按写入行数和剩余字节检查记录边界。整行截断、伪造长度和解码后的尾随字节均为执行错误。该检查不提供任意内容损坏检测。记录解码后的键和行、写入前的序列化暂存另计，不能据此断言全部工作内存已经受限。

归并按有序段的首记录建最小堆。跨段比较可能收到不兼容类型或非有限值，不能把比较错误当作相等或等到输出后再检查。堆化和替换堆顶直接返回比较错误，保持内存比较器的错误码、SQLSTATE 和消息。用两段、跨轮、已输出前缀后的换行以及预算归零验证，覆盖排序和窗口共用的归并。
