# 0204 多核 morsel 调度与统一资源账本

## 状态

C-08.1 收尾修复。该 ADR 约束当前向量扫描和直接冷计数路径的实现边界。worker 内部 stop 传播、统一 worker 上限、q15 独立配置验证和调度器窄测已完成。本次补修了 q15 测试对原始配置值的错误判断，并补充了 `MORS_PARALLEL_WORKERS=0` 的 Docker 证据。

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
