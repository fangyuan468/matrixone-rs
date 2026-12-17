# 同机同负载能力与性能对比

当前 Rust 对照构建统一使用 RocksDB。历史结果对应其冻结二进制与当时的存储后端。

本入口比较独立 MatrixOne（MO）与 mo-rust 容器的数据库层行为。第 103 块只接受本页列出的固定输入、共同功能正确性和合格性能批次；完整 Matrixflow 产品套件与开发替换达标线不在此入口内自动判定。

## 1. 固定输入与构建

- `compatibility/workloads/stage103.json` 覆盖第 82–101 块各一个代表场景，并定义 16 行 `workflow_app` 数据、索引、MOI 代表查询和窗口查询。
- DDL、八份 INSERT、`10_select_count.sql`、`q1.sql`、`q6.sql` 直接读取 `upstream/matrixone.toml` 固定 revision 的 MO 源码，不复制官方 SQL。
- `stage103.parquet` 是三行合成整数输入，以只读方式挂载到双方的 `/fixtures/stage103.parquet`。
- 默认 MO 基线为本地 `matrixorigin/matrixone:4.2.8`。镜像内 `mo-service` 的 commit 与固定 MO 源码的完整对应关系必须单独记录，不能由版本标签推定。
- 双方统一使用 `github.com/go-sql-driver/mysql v1.10.1`、显式启用的 `mysql_native_password`、UTC、`utf8mb4`、READ COMMITTED 和 `+00:00` 会话时区。

先编译 Go runner 并只读校验工作负载：

```sh
go build -o bin/mors-compare ./cmd/mors-compare
bin/mors-compare \
  -workload compatibility/workloads/stage103.json \
  -mo-source /path/to/matrixone \
  -validate-only
```

构建包含当前源码 revision 的 mo-rust 镜像：

```sh
docker build \
  --build-arg MORS_REVISION="$(git rev-parse HEAD)" \
  -f deploy/Dockerfile \
  -t mors:local .
```

官方正确性回放还需要已经编译的固定 tester；准备方式见 `make mo-tester` 和 `scripts/prepare_mo_tester.py`。tester 既有 `RSMetaData.java` 补丁保持原样。

## 2. 一次性隔离运行

下面的标签和输出目录必须未被使用。把 MO 源码路径替换为本机固定检出：

```sh
python3 scripts/mo_compare.py \
  --mo-source /path/to/matrixone \
  --tester-source target/mo-tester \
  --compare-binary bin/mors-compare \
  --mors-image mors:local \
  --label stage103-local \
  --output target/stage103-comparison/stage103-local \
  --warmup 2 \
  --repeat 3 \
  --operations 3 \
  --concurrency 1,4
```

脚本为双方分别创建全新容器和命名卷，发布动态 loopback 非 6001 端口，统一限制为 2 CPU、4 GiB memory 和 8 GiB memory-swap。Parquet 输入只读挂载。脚本不连接现有业务库，并在前后核对受保护容器的 ID、状态、启动时间和镜像。

Colima 的 VM loopback 发布端口若在 macOS 宿主不可达，脚本使用 `colima ssh-config` 启动独立 SSH 转发。转发显式设置 `ControlMaster=no`、`ControlPath=none` 和 `ExitOnForwardFailure=yes`，只转发本次端口；结束时终止本次 SSH 进程。其他 Docker 运行时若端口不可达会明确失败。

脚本先通过同一比较器的 `-readiness-only` 入口确认双方 SQL、认证和会话初始化可用，在空容器上完成官方 TPCH 生命周期，再运行会留下 publication 等自定义状态的能力与性能负载，避免 tester 的结尾清库受到后续场景干扰。脚本只清理由自己成功创建的容器和卷。官方 tester 返回 SQL 失败时保留结果和退出码，不将其改写成通过；runner、输入、资源采样或证据缺失等基础设施错误会使整个命令失败。

## 3. 正确性和性能资格

`report.json` 保存每条 SQL 的原文及 SHA-256、目标、开始时间、纳秒时延、列名和数据库类型、行值、affected rows、last insert id 及结构化错误。行值使用可空字符串，NULL 与空串保持不同。

能力场景和 TPCH 先在双方执行。性能查询随后逐条 preflight，只有双方成功且行值、列名完全一致才进入预热和正式批次。语义差异、单侧错误、相同或不同错误、元数据差异分别记录；跳过原因进入 `performance_skips`，不会计为通过。

正式批次按查询、重复和并发交替双方顺序。每个 worker 和 operation 都有原始测量；批次保存墙钟、吞吐、成功数、错误数、行摘要以及前后资源快照。预热错误、正式错误或行摘要偏离 preflight 都会取消性能资格。`derived-summary.json` 仅在双方全部重复合格、无错误且批次数完整时生成时延、吞吐和 CPU 比率。

## 4. 官方 TPCH 正确性

双方使用同一个 `scripts/mo_regression.py` 外部端点入口和同一个固定 tester 回放完整 `benchmark/tpch` scope，再分别提取以下四份文件：

- `01_DDL/01_create_table.sql`
- `02_LOAD/10_select_count.sql`
- `03_QUERIES/q1.sql`
- `03_QUERIES/q6.sql`

`official-selected.json` 保留 tester/wrapper 退出码、逐文件 total/success/failed/ignored/abnormal、上游跳过和基础设施诊断。只有文件执行完整、全部成功且没有忽略、异常、跳过或基础设施错误时，该文件才严格完整通过。官方 `.result` 用于正确性，不作为性能时延。

## 5. 证据与测量边界

输出目录包含：

| 文件 | 内容 |
|---|---|
| `environment.json` | 主机、Docker、源码 revision、镜像 ID、双方二进制 SHA-256、输入哈希和资源限制 |
| `targets.json` | 非秘密连接配置、客户端参数、持久性描述、数据规模和索引 |
| `report.json` | 全部逐语句结果、比较状态、原始时延、批次、汇总、资源和存储 |
| `derived-summary.json` | 非匹配项、性能资格及合格比率 |
| `official-selected.json` 与 `official/` | 四份官方文件的选择结果和完整 tester 证据 |
| `run-state.json` | 完成状态、创建资源和清理结果 |
| `protected-containers-*.json` | 既有容器前后状态 |
| 日志与 inspect | runner、官方 tester、容器、端口转发及最终容器配置 |

CPU 和 I/O 来自容器 cgroup v2 前后差值；平均容器 CPU 使用资源快照 `ObservedAt` 的实际采样窗口作为分母，包含采样命令开销，不使用更短的 SQL 批次墙钟。`memory.peak` 是容器启动以来的峰值。存储来自在线 `du`，不是原子快照。采样在批次墙钟外进行。数据规模以官方计数查询和 dataset 查询核对，不能把清单中的预期行数当作执行成功证明。

MO quickstart 使用 checksum-free DISK-V2，mo-rust 使用 redb `Durability::Immediate`；二者持久性保证不等价，真实断电和满盘恢复未由此框架验收。小数据、短批次和单容器结果不能外推到生产规模、分布式部署或宿主机全局资源。

能力场景是代表 SQL，不是完整功能矩阵。本运行不覆盖跨账号订阅重连、S3 网络 IO、完整 MOI 产品套件、完整 SQL 输入空间或真实故障恢复。任何性能结论只适用于具备资格的查询和当次冻结环境。

## 6. 历史冻结基线（`8420c98`，未通过功能门槛）

最终测量使用产品提交 `8420c9836b694fdbd1959e288b9ee48d1bb5c981`、镜像 `mors:stage103-8420c98`（image ID `sha256:5fa15cd4fc3ebd6e52b117247fa8ac52df4d1f4df272044216d140858dc82119`）及 Linux arm64 `mors` SHA256 `8829dd95b61ec7a4c184a587c3c2a943bb10a253e61647db68be16fa44a37f66`。实际比较器为 `bin/mors-compare`，SHA256 `8f0dedfc555563028ab17f86c8307e4788c30e9a78d7c5bc23d51f902e2564d8`，其冻结副本和调用日志位于最终证据目录。

运行参数为 `warmup=2`、`repeat=3`、每 worker 100 次操作、并发 1 和 4。14 份输入的语义摘要为 `e33aeabb4a4863112b939bfdc52d7f0d97125ad413c9d8ca875fbaea43080001`；`environment.json` 另保存清单文件哈希。TPCH `lineitem` 为 6005 行，MOI `workflow_app` 为 16 行，Parquet 为 3 行。索引、READ COMMITTED、持久性描述及全部版本见 `targets.json` 和机器审计。

### 共同功能与差异

报告包含 2132 条普通正确性结果、10 条性能 preflight 结果和 1071 组配对比较，双方结果无缺失。状态为：`match=1035`、`metadata_mismatch=25`、`row_mismatch=4`、`rust_error=2`、`different_errors=2`、`mo_error=2`、`same_error=1`。这些计数描述代表输入，不是完整功能通过率。

主要保留差异包括：

- CREATE DATABASE 的 affected rows 为 MO 1、Rust 0；外键级联删除的 affected rows 计数口径也不同。
- IVFFLAT `l2_distance` 的浮点文本存在精度差；publication 部分目录列的数据库类型不同。
- Rust 对 READ ONLY 写入返回 1792/25006，本次 MO 镜像允许写入，最终行集随之不同。
- `protected_databases` 回读在 Rust 返回 `text/schema mismatch`；保存查询结果的 PREPARE、`meta_scan` 能力和部分错误码不同。
- `mo_table_rows` 与隐藏列目录结果不同。所有原始 SQL、行值、列元数据和错误均保留，未把这些项目计为一致。

### 合格性能批次

五条查询均通过双方成功、行值及列名一致的 preflight，没有跳过。正式测量共 15000 次操作、100 次预热和 60 个批次，正式、预热及批次错误均为 0；所有时延为正，所有行摘要与各自 preflight 一致。下表为中位时延、中位批次吞吐和平均容器 CPU。百分位使用排序后 `int((n-1)*fraction+0.5)` 的零基最近秩索引；平均 CPU 使用资源采样窗口并包含采样命令开销。

| 查询 | 并发 | MO 时延 ms | Rust 时延 ms | MO ops/s | Rust ops/s | MO / Rust 平均 CPU |
|---|---:|---:|---:|---:|---:|---:|
| MOI active list | 1 | 0.447 | 0.414 | 2167.74 | 2370.31 | 0.420 / 0.321 |
| MOI active list | 4 | 0.872 | 0.637 | 2780.81 | 5428.20 | 0.859 / 0.823 |
| MOI candidate lookup | 1 | 0.405 | 0.362 | 2285.28 | 2691.49 | 0.372 / 0.282 |
| MOI candidate lookup | 4 | 0.803 | 0.603 | 3301.16 | 6156.19 | 0.974 / 0.724 |
| ROW_NUMBER | 1 | 0.448 | 0.443 | 2162.97 | 2245.33 | 0.381 / 0.347 |
| ROW_NUMBER | 4 | 0.724 | 0.628 | 4078.94 | 6030.15 | 1.017 / 0.885 |
| TPCH q1 | 1 | 2.381 | 102.421 | 415.84 | 9.14 | 0.829 / 0.991 |
| TPCH q1 | 4 | 5.020 | 270.966 | 629.42 | 15.06 | 1.799 / 1.993 |
| TPCH q6 | 1 | 1.322 | 63.546 | 647.03 | 14.74 | 0.683 / 0.982 |
| TPCH q6 | 4 | 2.025 | 128.606 | 1641.49 | 28.03 | 1.602 / 1.992 |

本批三个 MOI 小查询的 Rust 中位时延均较低；单并发 ROW_NUMBER 的差距很小。TPCH q1/q6 的 Rust 中位时延为 MO 的 **43.01–63.51 倍**，吞吐显著更低。这些结果支持按查询形状评价当前行执行器，不能支持通用 Rust 性能优势。双方持久性配置不等价，本表也不是同持久性保证下的性能排名。

性能汇总中的最高 `memory.peak` 为 MO **1,127,612,416 bytes（1075.38 MiB）**、Rust **28,536,832 bytes（27.21 MiB）**，是容器启动以来的峰值。在线非原子 `du` 前后样本为：

| 目标 | apparent bytes，前 → 后 | allocated KiB，前 → 后 |
|---|---:|---:|
| MO | 11,025,408 → 28,816,384 | 134,148 → 135,524 |
| Rust | 2,732,032 → 7,733,248 | 1,656 → 5,484 |

这些数字只描述本次空容器、小数据和短批次。CPU 采样含观测开销，存储样本不是一致性快照，不能外推到生产工作集或宿主机全局资源。

### 官方 TPCH 结果

| 目标 | 完整 scope，成功/总数 | DDL | 计数 | q1 | q6 | wrapper / tester exit |
|---|---:|---:|---:|---:|---:|---:|
| MO | 1305/1305 | 11/11 | 8/8 | 2/2 | 2/2 | 0 / 0 |
| Rust | 917/1305（388 failed） | 11/11 | 8/8 | 0/2 | 0/2 | 1 / 1 |

双方均无 ignored、abnormal、上游跳过或基础设施诊断。MO 四份指定文件严格完整通过，Rust 仅 DDL 和计数文件严格完整通过，`selected_official_files_accepted=false`。

Rust 官方 q1/q6 的直接错误是 `unknown database tpch`。前置 `11_select_count_snapshot.sql` 的 CREATE/RESTORE SNAPSHOT 未实现，但其中 DROP TABLE/DROP DATABASE 已执行，restore 失败后形成后续缺库连锁。这项结果不能写成 q1/q6 查询值不一致。独立比较器重新装载 TPCH 后，q1 四组原始值和列名双方一致，q6 双方均为 `43092.5479`，所以两条查询的性能批次具备资格；官方严格结果仍保持失败。官方 `.result` 的 q1 avg 列采用两位小数展示，直接驱动 preflight 保留更多精度，两种口径没有混用。

## 7. 设计来源、agent 适配与实测边界

> 以下描述第 6 节冻结候选当时的实现。现行主线已有列批执行、溢写与结果分帧，见[架构](architecture.md)和[原生接口](native-api.md)。

### 实际采用与未采用

| 来源 | 当前实际采用 | 边界 |
|---|---|---|
| MatrixOne 固定源码与官方测试 | 外部 SQL、目录、权限、事务行为基线；复用公开 TPCH 输入和 tester | 不直接复制 Go frontend 或整包 Go 内核；本地镜像与固定源码完整对应关系仍未核实 |
| go-mysql v1.16.0 | Go 负责 MySQL wire、连接、会话和认证 | Go 不维护第二套 SQL、事务或存储执行路径 |
| sqlparser-rs 0.53.0 | Rust SQL AST、MO 方言适配和显式绑定检查 | 未支持语法继续显式失败 |
| redb 4.5.0 | Immediate COW B+tree，本地目录、行和同步索引同事务提交 | 单机单写者及本地持久契约，不是复制日志、quorum 或完整 MO 隔离证明 |
| PostgreSQL 文档 | RC/SI/Serializable 的区别及序号空洞语义参考 | 未引入 PostgreSQL 服务器或代码 |
| 进程内版本化 C ABI | Go 与 Rust 以有界 JSON 整批结果交互 | 当时仍是 `Row=Vec<Cell>`，没有 Arrow 流、列式/向量化执行器或 spill |

SQLite WAL 仅用于存储组件实验，USearch 仅用于 ANN、过滤和可见性实验。DuckDB Vector/DataChunk、DataFusion/Arrow、TiKV Percolator/Multi-Raft、Neon WAL quorum/pageserver、Raft 论文及 raft-rs 是未来设计参考或候选，均未接入本次生产路径。当前没有已实现并可据此宣称的分布式论文协议。

面向 agent/MOI 的已交付适配由第 82–101 块的代表场景覆盖，包括 JSON_VALID/通配路径、UNNEST、ROW_NUMBER、保存查询结果、IVFFLAT、身份/隐藏列/关系统计、权限与角色规则/remap hint、publication/subscription、Parquet 和有界布尔链。第 101 块已完成真实 Matrixflow focused workspace 生命周期验收；本次未启动或验收完整 MOI 产品。

### Rust 核心替换与 Go 证据

当前本地形态把 Go 应用层与 Rust 内核放入一个进程，不要求为本次单机 SQL 启动 MO 的 CN/TN/LogService 拓扑。上表三个 MOI 小查询及时延、内存峰值和在线存储样本提供了本次实测收益；统一目录、行和索引提交及显式资源预算提供工程边界。消除的是当前本地部署对完整 MO 服务拓扑的依赖，分布式计算、存储、复制和恢复职责仍需后续实现，不能视为被删除的无效负担。

固定 MO 依赖图实验加载 1295 个包，其中 288 个为 MO 包；frontend 直接依赖 parser、compile、txn、engine 和 vector，说明整包复用会保留 Go 内核。合成 FFI 微基准中，逐行调用为 25.81 ns/行，1024 行批调用为 0.08484 ns/行，只支持较粗跨语言边界的设计，不是数据库或语言排名。

本批 MOI 结果是整个 Go/Rust 系统与整个 MO 的端到端对照，没有通过 profiling 分离 Go 的贡献，也没有同持久性、同内核仅替换 Go 的实验。TPCH q1/q6 还出现明显回退。因此，`isolated_go_optimization_demonstrated=false`；现有证据不能宣称已经量化解决 MO Go 实现的性能问题。

冻结数字、逐文件哈希、原始证据索引及压缩包校验见[最终机器审计](../compatibility/results/2026-11-21-same-host-comparison-final-audit-macos-arm64.json)。原始目录为 `target/stage103-verification/final-comparison-8420c98/`，压缩副本为 `target/stage103-verification/final-comparison-8420c98-evidence.tar.gz`。

## 8. 纠偏候选 c3

候选使用同一未提交源码状态构建，HEAD 为 `8420c9836b694fdbd1959e288b9ee48d1bb5c981`，源码指纹为 `cc839011e6bae964bc48d925a6a594d219a0d0259fee87184517f13cd3f01fb7`。镜像 `mors:stage103-correction-c3` 的 image ID 为 `sha256:d21151d9b5775b09a4c1d6dbcc62f9c5ad9c5c1b17756d65fde51a19cbcfc47e`，Linux arm64 `mors` SHA256 为 `36f291c30a85c3154f05a5a8a07dac2759a361cd93e9a77ab3fc01004c5f3be4`。

### 差异台账与官方 TPCH

统一重放使用 `warmup=2`、`repeat=3`、`operations=100`、`concurrency=1,4`，wrapper exit 0、耗时 316 秒，清理无错误。1071 组配对为 `1063 match / 2 row_mismatch / 1 rust_error / 2 mo_error / 3 same_error`，28 项由历史基线转为 match，无新增非匹配项。这些计数是语句配对结果，不是独立能力数或功能通过率。

| 保留机制 | 配对数 | 分类与原始差异 |
|---|---:|---|
| READ ONLY 事务 | 2 | MO 允许 INSERT、Rust 返回 1792/25006；最终 MO `[1],[2]`、Rust `[2]`，属于 MO 兼容语义差异及连带结果 |
| 估计关系统计 | 1 | MO 默认估计 `mo_table_rows=0`、Rust 当前事务精确值为 2；独立诊断中 MO `mo_table_stats.force_update=yes` 后为 2 |
| protected_databases 清空 | 1 | 双方均返回 20101/HY000，不计 Rust 收益 |
| saved-result 参数及 PREPARE | 2 | 双方分别同错 20301、20400，不计 Rust 收益 |
| MO PREPARE meta_scan | 2 | MO 在 PREPARE 返回 20301、EXECUTE 连带 20400；Rust 返回 `savedRowCount=3, queryRowCount=3`，保留为参考单侧能力边界 |

完整 36 项基线台账、八项最终差异和双方原始结果见 `target/stage103-correction/difference-ledger-8420c98.json` 与 `target/stage103-correction/final-difference-ledger-c3.json`；`framework_or_comparison_issues=[]`。c2 的 SHOW RULES wire 类型回归已在 c3 恢复 match，持久目录仍为 TEXT。

官方完整 `benchmark/tpch` 使用未修改用例和 tester：MO `1305/1305`、wrapper/tester exit 0/0；Rust `1254/1305`、51 failed、exit 1/1。DDL `11/11`、计数 `8/8`、q1/q6 各 `2/2`、snapshot 前置 `162/162` 和 cleanup snapshot `73/73` 均严格通过。51 项失败包括 17 个独立查询直接失败、17 个 query-cache 同形失败和 17 个结果读取连带失败；直接失败为 11 个 JOIN candidate 128 MiB 预算、5 个 `query interrupted` 和 1 个 q15 未支持形状。`query interrupted` 根因仍为 **Unverified**。逐条文件、行号、SQL SHA256 和原始错误见 `target/stage103-correction/tpch-failure-ledger-c3.json`。

### mysqlslap 原始负载阶梯

输入由 mysqlslap 9.7.1 `--only-print --auto-generate-sql-load-type=mixed` 生成，保留原始 INSERT/SELECT、AUTOCOMMIT=0 和 COMMIT。双方容器均限 2 CPU、4 GiB memory、8 GiB memory-swap；setup 不计入工作墙钟。MO 四层均 `executed=planned`、错误率 0：

| 层级 | 并发 | 操作数 | 工作墙钟 s | ops/s | p50 / p95 / p99 ms | 最终行数 | 平均 CPU |
|---|---:|---:|---:|---:|---:|---:|---:|
| smoke | 1 | 223 | 0.139946 | 1593.467 | 0.553 / 1.195 / 2.436 | 199 | 0.311 |
| tier1 | 1 | 553 | 0.875276 | 631.801 | 1.123 / 3.220 / 11.569 | 749 | 0.412 |
| tier2 | 4 | 4412 | 5.258593 | 839.008 | 4.299 / 9.868 / 12.197 | 3999 | 0.725 |
| tier3 | 8 | 8824 | 20.952745 | 421.138 | 16.853 / 37.962 / 53.366 | 8999 | 1.061 |

MO 各层结束时的容器启动以来 `memory.peak` 依次为 456024064、631177216、835395584、1212342272 bytes；各层 cgroup 写 IO delta 为 958464、3702784、17010688、43917312 bytes，读 IO delta 均为 0。最终排序内容 SHA256、分语句类型百分位及完整资源样本见机器汇总。

Rust 在 smoke setup 0 的 ``CREATE SCHEMA `stage103_bench_smoke` `` 返回 `Error 1235 (0A000): SQL statement is not implemented`，进程 exit 2，tier1–tier3 按规则未执行。因此上表只是 MO 参考观察，没有双方 OLTP 吞吐或时延排名，也未通过替换负载门槛。

### SF0.05 官方 TPC-H 查询

electrum/tpch-dbgen commit `32f1c1b92d1664dba542e927d23d86ffa57aa253` 生成 432844 行，`lineitem=299814`。双方完整执行 q1–q22 preflight，只有行值、列名和列类型完全一致的 q1/q6 进入三次重复测量。q1 的 Rust 第 2 次重复返回 `Error 1317 (70100): query interrupted`，错误率 1/3，整项取消性能资格。q6 双方三次均成功且逐次等于 preflight：

| 目标 | 成功/执行 | p50 ms | p95 ms | p99 ms | 成功查询吞吐/s |
|---|---:|---:|---:|---:|---:|
| MO | 3/3 | 6.673 | 7.160 | 7.160 | 147.022 |
| Rust | 3/3 | 2875.368 | 3022.852 | 3022.852 | 0.342 |

q6 的 Rust 中位时延为 MO 的 **430.87 倍**。三次重复使用最近秩百分位，样本量很小，不能外推为稳定尾延迟或生产结论。q1/q6 合并测量命令的平均 CPU 为 MO 0.7687、Rust 0.9965，`memory.peak` 为 MO 1701318656、Rust 551714816 bytes，cgroup 写 IO delta 为 MO 12288、Rust 0 bytes；这些资源值包含 q1 失败，不能归因到 q6 单查询。

benchmark wrapper exit 0、耗时 194 秒；该退出码只表示编排和资源清理完成，各 SQL 错误仍按原始结果保留。没有进程级超时或容器 OOM 记录，引擎预算拒绝与 `query interrupted` 已单列。输入、工具与镜像哈希、dbgen/dists.dss 哈希、逐层命令、原始事件及完整 CPU/内存/IO 见 `target/stage103-correction/benchmark/benchmark-summary-c3.json` 和 `run-c3/`。本次容器、卷及 SSH 转发已清理，受保护容器前后一致。MO DISK-V2 与 redb `Durability::Immediate` 的持久性保证不可比。
