# 架构决策索引

先读[当前架构](../architecture.md)与[开发路线](../roadmap.md)。本页按议题列出关键决定及适用范围。ADR 记录作出决定时的条件，同一议题可能经过多次修订。历史编号有重复，引用时使用完整文件链接。

| 议题 | 当前依据 | 历史边界 |
|---|---|---|
| 进程与语言边界 | [0001 Go 与 Rust](0001-go-application-rust-kernel.md) · [原生接口](../native-api.md) | [0002 拓扑](0002-local-and-cluster-topology.md)的集群部分是候选。[0003 纵向实现](0003-local-sql-vertical-slice.md)记录早期原型 |
| 持久化 | [0192 单一列存和格式 91](0192-single-column-engine.md) | [0178 列存演进](0178-rocksdb-column-engine.md)中的双轨阶段已结束。[0191 格式 90](0191-single-storage-format.md)已被 0192 取代 |
| 执行统一 | [0193 扫描](0193-unify-vector-executor-p1.md) → [0194 聚合与窗口](0194-unify-vector-executor-p2.md) → [0195 JOIN](0195-unify-vector-executor-p3a.md) → [0196 集合与派生来源](0196-unify-vector-executor-p3b.md) → [0197 子查询与分组](0197-unify-vector-executor-p3c1.md) → [0198 关联子查询](0198-unify-vector-executor-p3c2.md) → [0199 统一子查询绑定和物理执行](0199-unify-vector-executor-p3c3.md) → [0200 统一查询执行入口](0200-single-query-executor.md) | [0182 草案](0182-vectorized-execution-engine.md)和[0179 关联优化](0179-general-correlated-subquery-decorrelation.md)保留设计背景，旧回退不作为最终目标 |
| 事务与并发 | [0122 单机事务](0122-single-node-transaction-evolution.md) · [0125 RC](0125-read-committed-snapshot-and-writer-wait.md) · [0174 行锁](0174-local-row-locks.md) · [0203 服务可重复读](0203-service-repeatable-read.md) · [0212 本地提交可见进度](0212-local-logtail-admission.md) · [0214 短期读点](0214-short-lived-read-points.md) | [0184 分布式前置契约](0184-distributed-readiness-prerequisites.md)中格式原型已撤下。同号的[会话空闲超时](0184-mysql-session-idle-timeout.md)是独立议题 |
| 关联子查询 | [0210 整数等值存在性集合](0210-correlated-exists.md) | C-08.3 在现有语句预算内去重，保留分区和残余条件路径 |
| 单机多核执行 | [0204 多核 morsel 调度](0204-multicore-morsel-scheduler.md) · [0222 工作线程复用](0222-bound-query-and-workers.md) | C-08 已完成固定 fixture 的 lane 命中、并发取消、资源归还和 cancel-and-drain 证据。冷块扫描与 ORDER BY 输入扫描可命中 worker lane，Hash Join、ORDER BY 排序主体和关联子查询主体仍由 producer 执行。C-08 当时的计数只证明路径命中 |
| 向量检索 | [0153 事务性 IVFFlat](0153-transactional-ivfflat.md) · [0207 训练与发布边界](0207-ivfflat-training-publication.md) · [0211 余弦距离](0211-scaled-cosine.md) | 保留显式训练。事务内替换仍阻塞其他写者，在线重建未交付 |

## 开发库与执行器

[0221 扫描输出、列引用和外排预算](0221-execution-buffers.md)记录执行器的配置、调度和资源边界。

- [0218 模块职责、根查询选项和列绑定](0218-kernel-module-ownership.md)
- [0219 连续向量与微秒时间列](0219-compact-execution-columns.md)
- [0220 行头与当前位置](0220-binary-row-metadata.md)
- [0222 绑定逻辑计划与常驻工作线程](0222-bound-query-and-workers.md)
- [0223 原生行结果的内存所有权与续批](0223-result-continuation.md)
- [0224 Session 的语句阶段和预处理入口](0224-session-statement-stages.md)
- [0225 绑定后的比较类型与 JOIN 谓词求值位置](0225-bound-comparison-and-join-predicates.md)
- [0226 二进制预处理的会话绑定上下文](0226-binary-prepared-session-context.md)
- [0227 比较、谓词移动与结果传输预算](0227-bound-semantics-and-gateway-result-budget.md)

## 设计参考

- [固定 MO 子查询改写](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/flatten_subquery.go#L548-L745)展示非等值关联聚合和空匹配计数。[DuckDB 关联规划](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/planner/binder/query_node/plan_subquery.cpp#L461-L518)展示何时可按依赖键去重。
- [DuckDB 流水线调度](https://github.com/duckdb/duckdb/blob/c3bea7d613bd28a9ef7408b12d55e2134ba2e83a/src/parallel/pipeline.cpp#L162-L206)同时考虑输入、算子和输出端并行能力。用于阶段 C 的取舍。
- [固定 MO 向量排序规划](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/apply_indices_vector.go#L555)与 [HNSW 参数](https://github.com/matrixorigin/matrixone/blob/f964de9bf3494da9afed7e001f0b44ba23b6f8eb/pkg/sql/plan/hnsw.go#L136)用于阶段 D 的兼容核对。源码对照不能代替客户端实测。
