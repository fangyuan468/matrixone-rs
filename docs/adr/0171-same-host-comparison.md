# ADR 0171：同机同负载能力与性能对比

- 日期：2026-11-21
- 状态：已实现
- 范围：第 103 块的独立 MO/mo-rust 数据库层比较、原始结果和官方 TPCH 正确性证据

## 背景

既有官方回放只连接 mo-rust，没有同一客户端下 MO 与 mo-rust 的逐语句结果和性能记录。第 103 块需要先确认共同功能，再评价时延、吞吐、CPU、内存和存储；语义不同、未实现和基础设施失败必须保留，不能转换为性能收益。

## 决策

### 同一输入和客户端

`compatibility/workloads/stage103.json` 为第 82–101 块各保留一个代表场景，性能侧使用固定 MOI `workflow_app` 查询形状、窗口查询及固定 TPCH 小数据集。DDL、八份 INSERT、计数、q1 和 q6 直接只读加载固定 MO revision 的官方文件，不在清单中复制这些 SQL。三行 Parquet 输入也按内容哈希固定，并以只读挂载提供给双方。

`internal/compare` 对清单、官方文件和附加输入计算确定性 SHA-256。双方统一使用 `go-sql-driver/mysql v1.10.1`、显式启用 `mysql_native_password`、UTC、`utf8mb4`、READ COMMITTED、相同时长和包大小参数；每条连接显式设置隔离级别和时区。认证值只从环境变量读取，报告只记录环境变量名及非秘密认证插件开关。

### 正确性先于性能

原始 `StatementResult` 保存 SQL 身份、列名和数据库类型、可区分 NULL/空串的行值、affected rows、结构化错误、开始时间和纳秒时延。比较器分别保存行值、列名、列类型和 affected rows 是否一致。相同错误、不同错误、单侧错误和元数据差异均为独立状态。

每个性能查询先在双方执行 preflight。只有双方成功且行值和列名一致时才进入预热与正式测量；其他查询保留明确的 `performance_skips`。预热和正式操作都保存原始时延及行摘要。正式批次中任何错误、预热偏差或行摘要变化都会取消该批次的性能资格。

正式批次按查询、重复和并发交替双方顺序。吞吐为成功操作数除以批次墙钟；延迟分布仅统计成功操作。汇总比率还要求双方全部重复满足正确性资格且没有错误。

### 隔离生命周期与资源证据

`scripts/mo_compare.py` 只创建本次命名的容器和卷，使用动态 loopback 非 6001 端口、空数据目录和相同的 2 CPU、4 GiB memory、8 GiB memory-swap 上限。既有业务容器、6001 和数据目录不属于运行输入。脚本在前后记录既有容器 ID、状态和 StartedAt，只清理由本次创建的资源。

CPU、I/O 使用容器 cgroup v2 前后差值；平均容器 CPU 的分母是资源快照 `ObservedAt` 的实际采样窗口，包含采样命令开销，不使用更短的 SQL 批次墙钟。内存记录 current 和自容器启动以来的 peak；存储记录 live `du` 前后值。采样在批次墙钟外进行，live 存储不是原子快照。这些指标描述单容器观测值，不推导宿主机全局能耗或分布式成本。

MO 使用本地 `matrixorigin/matrixone:4.2.8` quickstart DISK-V2 配置；mo-rust 使用 redb `Durability::Immediate`。两者持久性配置和恢复边界分别记录，不宣称等价。镜像报告 commit `10d204b` 与固定 MO 源码 `f964de9b…` 的完整对应关系保持 Unverified。

### 官方正确性与验收边界

现有 `scripts/mo_regression.py` 复用同一 tester 和结果解析，增加显式 loopback 非 6001 外部端点。外部目标必须提供冻结镜像内二进制 SHA-256，原 host 启动方式保持可用。完整 TPCH scope 先在空容器完成装载、回放和清理，再执行会留下 publication 等状态的能力与性能负载，避免跨阶段清库干扰。另提取 `01_create_table.sql`、`10_select_count.sql`、`q1.sql`、`q6.sql` 的严格完整结果；忽略、未执行、异常和基础设施诊断均不算通过。

原始报告禁止断言完整 Matrixflow 产品验收或开发替换达标线完成。本块没有新内核算法，不改变存储格式、ABI、wire、预算和持久化语义。

## 验证

- Go 测试覆盖语句拆分、重复输入摘要、官方输入变化、NULL/空串、列名差异、原始 schema、重复/孤儿 measurement、明确跳过、cgroup 解析和汇总。
- Python 测试覆盖非 6001 外部端点、双目标性能资格、错误保留和四份官方文件严格完整性。
- 最终同一镜像候选运行双方正确性、预热、正式批次、资源/存储采样和官方 TPCH 回放；实际数字及未覆盖范围记录在兼容性报告，不由本 ADR 预设。
