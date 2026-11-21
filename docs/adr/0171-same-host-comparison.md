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

### 冻结验收结果（2026-11-21）

- 产品提交 `8420c9836b694fdbd1959e288b9ee48d1bb5c981`、镜像 `mors:stage103-8420c98` 和实际比较器 SHA256 `8f0dedfc555563028ab17f86c8307e4788c30e9a78d7c5bc23d51f902e2564d8` 已完成同一轮正式运行。共享 readiness、比较器和清理均成功，本次容器及卷已删除，受保护容器前后记录逐字一致。
- 20 个能力场景和固定 TPCH 输入形成 1071 组配对比较：`match=1035`、`metadata_mismatch=25`、`row_mismatch=4`、`rust_error=2`、`different_errors=2`、`mo_error=2`、`same_error=1`。差异及单侧错误均保留原始结果，未转换为通过。
- 五个性能查询全部具备资格，无跳过。`warmup=2`、`repeat=3`、每 worker 100 次、并发 1/4 共形成 15000 条正式测量和 60 个批次，错误为 0，所有时延为正且行摘要保持一致。独立审计重新计算了操作数、中位数、吞吐和 CPU 采样窗口。
- 三个 MOI 小查询的 Rust 中位时延较低；TPCH q1/q6 的 Rust 中位时延为 MO 的 43.01–63.51 倍。最高容器 `memory.peak` 分别为 MO 1,127,612,416 bytes 和 Rust 28,536,832 bytes。持久性配置不等价，结果不构成同保证性能排名或通用语言结论。
- 官方完整 TPCH scope：MO `1305/1305`、wrapper/tester exit 0/0，四份指定文件全严格通过；Rust `917 success/388 failed`、exit 1/1，DDL `11/11`、计数 `8/8` 通过，q1/q6 各 `0/2`。Rust 的 snapshot/restore 未实现导致后续 `unknown database tpch`，不能改写为 q1/q6 值不一致。独立比较器重载后的 q1/q6 原始行值和列名双方一致，官方严格失败保持不变。
- 最终机器审计保存环境、版本、输入、逐语句状态、性能与官方计数、差异分类、原始产物哈希和压缩包校验。完整 `make check` 与 `make inventory` 的实际退出状态记录在审计中；完整表格和分析见[同机对比说明](../same-host-comparison.md#6-历史冻结基线8420c98未通过功能门槛)及[机器审计](../../compatibility/results/2026-11-21-same-host-comparison-final-audit-macos-arm64.json)。

### 纠偏候选 c3 复验

- c3 统一重放 exit 0、耗时 316 秒，1071 组配对为 `1063 match / 2 row_mismatch / 1 rust_error / 2 mo_error / 3 same_error`，28 项由基线转为 match，无新增非匹配项。剩余差异按 READ ONLY、估计统计、双方同错和 MO 单侧 PREPARE 能力边界分类，原始结果见 `target/stage103-correction/final-difference-ledger-c3.json`。
- 官方完整 TPCH 为 MO `1305/1305`、Rust `1254/1305`（51 failed）；四份选定文件双方严格通过，snapshot 前置 `162/162`、cleanup snapshot `73/73`。51 项失败为 17 个独立直接失败、17 个 query-cache 同形失败和 17 个结果读取连带失败，未通过提高预算或修改预期消除。
- mysqlslap 原始负载在 MO 完成 smoke/tier1/tier2/tier3；Rust 在 smoke setup 的 `CREATE SCHEMA` 返回 1235，未形成 OLTP 性能对照。SF0.05 TPC-H 的 q1 因正式重复一次 `query interrupted` 取消资格；q6 三次行值、列名、列类型均一致，Rust 中位时延为 MO 的 430.87 倍。
- benchmark 的机器审计重新核对操作数、吞吐、最近秩百分位、最终内容摘要、逐次结果、错误率和资源窗口。原始证据及命令见 `target/stage103-correction/benchmark/benchmark-summary-c3.json`；编排 exit 0 不覆盖 SQL 层失败。

本块接受的是对比框架及上述有界实测，不接受完整 MO SQL、完整 Matrixflow 产品套件或开发替换达标线。完整 `make check` 按安排取消。真实断电、满盘、生产规模和分布式场景仍未验证。
