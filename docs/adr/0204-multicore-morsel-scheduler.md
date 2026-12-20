# 0204 多核 morsel 调度与统一资源账本

## 状态

C-08 第一轮实现。该 ADR 约束当前向量扫描和直接冷计数路径的实现边界。Linux Docker 门禁和 1、2、4 worker 窄测试已完成，未收集足够重复样本支持性能结论。

## 背景

旧的 `CpuPool` 用进程级单一 worker 标志限制了所有执行协调者。共享许可虽然限制了协调者和 worker 的总数，冷计数路径仍直接创建 scoped 线程并使用整数预算。普通冷块扫描因此只能形成一个协调者和一个 worker，多个查询也可能在独立路径上重复超卖 CPU 和工作内存。

## 决定

`CpuPool` 使用启动时确定的 `min(available_parallelism, MORS_PARALLEL_WORKERS)` 作为共享许可数，缺省值为主机可用并行度。等待许可的查询取得单调递增的 FIFO ticket。取消会从等待队列移除 ticket 并唤醒其他等待者。协调者持有一个许可，worker lane 只有真正执行输入时才取得许可，阻塞接收和存储 I/O 通过现有 `Coordinator` 接口归还许可。

一次 scoped worker 生命周期创建 `limit - 1` 个 lane。每个 lane 只有一个有界输入槽和一个有界结果槽，`Worker` 按提交顺序记录 lane 并按相同顺序 drain，保证批次合并顺序。worker 只持有自己的 reader、输入和局部结果。普通冷块扫描让所有 lane 从共享的只读块游标取块，协调者处理一个块并按输出 channel 消费 worker 结果。直接聚合路径在提交下一个批次前先取得共享 CPU 许可，并从查询 `Budget` 派生并行子预算，每个 worker 在扫描前先 reservation。

`Budget` reservation 发生在 worker 扫描开始前，队列和结果的在途数量由 lane 数和固定同步 channel 容量限制。已有 `SpillReservation` 继续负责进程级 spill 上限。取消、worker 错误、结果通道断开和 scoped join 错误沿原有错误路径退出，RAII 释放 CPU、Budget 和 spill reservation。

`ObjectCache` 继续使用全局互斥锁。新增命中、未命中、锁等待、错误和取消计数，锁等待通过非阻塞尝试失败后计数。没有 Linux 对照数据前不改变缓存结构。

## 对照与取舍

DuckDB 的 `src/parallel/task_scheduler.cpp` 和 `src/parallel/task_executor.cpp` 采用数据库级 worker pool、队列任务和取消时的任务回收。`pipeline_executor.cpp` 与 `pipeline_schedule.cpp` 还把 pipeline 依赖、局部执行状态和阻塞任务分开处理。mors 当前保持 scoped 生命周期和存储视图借用关系，因此先采用每 lane 一个有界槽的任务队列，没有引入常驻线程或 work stealing。worker 只接收可跨线程拥有的输入，结果在协调者处按提交顺序归并。

MatrixOne 的 `pkg/vm/pipeline/pipeline.go`、`pkg/vm/process/process2.go` 和 `pkg/sql/colexec/hashjoin` 展示了 pipeline 批循环、每个 operator 的 local state 以及错误时清理并行 process 的机制。mors 复用这些机制上的职责划分，但保留 Rust `View`、`Budget`、MOBJ 读保护和 Go↔Rust ABI 边界，不复制 Go process 或其批表示。

## 保留限制

当前第一轮只把普通冷块扫描、直接冷计数和直接聚合测试路径接入统一 CPU 许可。复杂算子的局部状态仍由各自算子契约管理。冷计数的生产入口已经接收查询 `Budget`，旧的测试辅助入口使用独立合成预算。并行度、吞吐、尾延迟、峰值内存、缓存锁等待和 spill 字节必须在 Linux Docker 中以 1、2、4 worker 使用同一份合成数据重复测量后，才可声明收益或退化。

## 验证结果

`execute_frames_an_ordered_result_above_eight_mib` 在 `MORS_PARALLEL_WORKERS=1`、`2`、`4` 下分别通过，单次耗时为 0.99 秒、0.96 秒和 0.93 秒。调度器单元测试验证 CPU limit 为 1、2、4 时的 lane 数为无、1、3，四许可测试观察到 3 个不同 worker 线程。完整 `make check-docker` 以退出码 0 完成，Rust 单元测试为 884 通过、37 忽略，集成测试为 1171 通过、1 忽略，Go race 测试和 `go vet` 通过。上述单次耗时不构成性能收益或退化结论。
